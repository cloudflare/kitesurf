// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Module resolution, dynamic import delegation, and the `ks_import` promise.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;

use js_sys::{Array, Function, Object, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::error::{ErrorKind, JsError};
use wind::module::runtime::{ImportProgress, ModuleRuntime, ModuleSource, ModuleSourceLoader};
use wind::value::Value;
use wind::vm::Vm;

use super::backend::{V8Host, js_error_from_v8, v8_error_to_wind};
use super::handles::{SharedRef, VmSwap};
use super::realm::{convert_in, convert_out, drain_in};
use super::runtime::{RuntimeError, with_page_realm};
use crate::js::wind_bridge::WindBridgeHost;

const DEFAULT_BASE: &str = "https://kitesurf.local/";

type ModuleKey = (String, Option<String>);
type RequestList = Vec<(String, Option<String>)>;
type ResolveKey = (Option<String>, String, Option<String>);

#[derive(Clone)]
enum CachedSource {
    Source(String),
    Json(String),
    Text(String),
    NativeNamespace(JsValue),
}

impl CachedSource {
    fn into_module_source(self, vm: &mut Vm, shared: &SharedRef) -> ModuleSource {
        match self {
            CachedSource::Source(text) => ModuleSource::Source(text),
            CachedSource::Json(text) => ModuleSource::Json(text),
            CachedSource::Text(text) => ModuleSource::Text(text),
            CachedSource::NativeNamespace(namespace) => {
                ModuleSource::Namespace(convert_in(vm, shared, &namespace))
            }
        }
    }
}

struct ModuleState {
    runtime: ModuleRuntime,
    namespaces: HashMap<ModuleKey, JsValue>,
    inflight: HashMap<ModuleKey, Promise>,
    source_inflight: HashMap<ModuleKey, Promise>,
    sources: HashMap<ModuleKey, CachedSource>,
    requests: HashMap<ModuleKey, RequestList>,
    resolved: HashMap<ResolveKey, String>,
}

impl ModuleState {
    fn new() -> Self {
        Self {
            runtime: ModuleRuntime::new(),
            namespaces: HashMap::new(),
            inflight: HashMap::new(),
            source_inflight: HashMap::new(),
            sources: HashMap::new(),
            requests: HashMap::new(),
            resolved: HashMap::new(),
        }
    }
}

thread_local! {
    static MODULE_STATE: RefCell<Option<ModuleState>> = const { RefCell::new(None) };
}

pub(crate) fn reset_module_state() {
    MODULE_STATE.with(|cell| *cell.borrow_mut() = None);
}

fn try_with_module_state<T>(run: impl FnOnce(&mut ModuleState) -> T) -> Option<T> {
    MODULE_STATE.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        let state = slot.get_or_insert_with(ModuleState::new);
        Some(run(state))
    })
}

fn page_base_url() -> Option<String> {
    let global = super::global_this();
    let location = Reflect::get(&global, &JsValue::from_str("location")).ok()?;
    Reflect::get(&location, &JsValue::from_str("href"))
        .ok()?
        .as_string()
}

pub(crate) fn resolve_module(
    specifier: &str,
    referrer: Option<&str>,
    _mod_type: Option<&str>,
) -> Result<String, String> {
    let base = referrer
        .map(str::to_owned)
        .or_else(page_base_url)
        .unwrap_or_else(|| DEFAULT_BASE.to_owned());
    if let Some(mapped) = resolve_with_import_map(specifier, &base)? {
        return Ok(mapped);
    }
    if specifier.starts_with("http://") || specifier.starts_with("https://") {
        return Ok(specifier.to_owned());
    }
    match url::Url::parse(&base).and_then(|base| base.join(specifier)) {
        Ok(url) => Ok(url.to_string()),
        Err(_) => Ok(specifier.to_owned()),
    }
}

fn resolve_with_import_map(specifier: &str, base: &str) -> Result<Option<String>, String> {
    let global = super::global_this();
    let Ok(hook) = Reflect::get(&global, &JsValue::from_str("__ks_resolve_import_map")) else {
        return Ok(None);
    };
    let Ok(hook) = hook.dyn_into::<Function>() else {
        return Ok(None);
    };
    let resolved = hook
        .call2(
            &global,
            &JsValue::from_str(specifier),
            &JsValue::from_str(base),
        )
        .map_err(|error| format!("module refused for {specifier}: {}", rejection_text(&error)))?;
    resolved
        .as_string()
        .map(Some)
        .ok_or_else(|| format!("module refused for {specifier}: non-string resolution"))
}

pub(crate) fn call_v8_import(
    vm: &mut Vm,
    shared: &SharedRef,
    spec: &JsValue,
    referrer: &JsValue,
    opts: &JsValue,
) -> Result<JsValue, JsError> {
    let global = super::global_this();
    let hook = {
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
        Reflect::get(&global, &JsValue::from_str("__ks_import"))
    }
    .ok()
    .and_then(|value| value.dyn_into::<Function>().ok())
    .ok_or_else(|| JsError::new(ErrorKind::TypeError, "dynamic import is unavailable"))?;
    let args = Array::new();
    args.push(spec);
    args.push(referrer);
    args.push(opts);
    let result = {
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
        Reflect::apply(&hook, &JsValue::UNDEFINED, &args)
    };
    result.map_err(|error| v8_error_to_wind(vm, shared, &error))
}

fn internal_hook(name: &'static str) -> Option<Function> {
    crate::js::internals::get(name).and_then(|value| value.dyn_into::<Function>().ok())
}

/// Describes a thrown or rejected V8 value for the message of a failed import.
fn rejection_text(error: &JsValue) -> String {
    error
        .as_string()
        .unwrap_or_else(|| js_error_from_v8(error).to_string())
}

async fn await_promise(value: &JsValue) -> Result<JsValue, String> {
    let promise = Promise::resolve(value);
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(|error| rejection_text(&error))
}

async fn try_native_import(url: &str, module_type: Option<&str>) -> Option<JsValue> {
    let hook = internal_hook("nativeImport")?;
    let module_type = module_type.map_or(JsValue::UNDEFINED, JsValue::from_str);
    let result = hook
        .call2(&JsValue::UNDEFINED, &JsValue::from_str(url), &module_type)
        .ok()?;
    let value = await_promise(&result).await.ok()?;
    if value.is_undefined() || value.is_null() {
        return None;
    }
    Some(value)
}

enum FetchedModule {
    Namespace,
    Source(String),
    Json(String),
    Text(String),
}

fn json_text(value: &JsValue) -> Option<String> {
    let text = js_sys::JSON::stringify(value).ok()?;
    Some(String::from(&text))
}

fn namespace_to_payload(
    url: &str,
    value: JsValue,
    module_type: Option<&str>,
) -> Result<FetchedModule, String> {
    if let Some(text) = value.as_string() {
        return Ok(match module_type {
            Some("json") => FetchedModule::Json(text),
            Some("text") => FetchedModule::Text(text),
            _ => FetchedModule::Source(text),
        });
    }
    if !value.is_object() {
        return Err(format!(
            "module body for {url} is neither source nor a namespace"
        ));
    }
    match module_type {
        Some("json") => {
            let default = Reflect::get(&value, &JsValue::from_str("default"))
                .map_err(|error| format!("module refused for {url}: {}", rejection_text(&error)))?;
            let text =
                json_text(&default).ok_or_else(|| format!("module refused for {url}: json"))?;
            Ok(FetchedModule::Json(text))
        }
        Some("text") => {
            let default = Reflect::get(&value, &JsValue::from_str("default"))
                .map_err(|error| format!("module refused for {url}: {}", rejection_text(&error)))?;
            let text = default
                .as_string()
                .ok_or_else(|| format!("module refused for {url}: text"))?;
            Ok(FetchedModule::Text(text))
        }
        _ => {
            let _ = value;
            Ok(FetchedModule::Namespace)
        }
    }
}

async fn fetch_via_hook(
    hook: &Function,
    url: &str,
    referrer: &str,
    module_type: Option<&str>,
) -> Result<FetchedModule, String> {
    let module_type_js = module_type.map_or(JsValue::UNDEFINED, JsValue::from_str);
    let promise = hook
        .call3(
            &JsValue::UNDEFINED,
            &JsValue::from_str(url),
            &JsValue::from_str(referrer),
            &module_type_js,
        )
        .map_err(|_| format!("fetchModuleSource({url}) threw"))?;
    let value = await_promise(&promise)
        .await
        .map_err(|error| format!("module refused for {url}: {error}"))?;
    namespace_to_payload(url, value, module_type)
}

async fn fetch_via_fetch(url: &str, module_type: Option<&str>) -> Result<FetchedModule, String> {
    let global = super::global_this();
    let fetch = Reflect::get(&global, &JsValue::from_str("fetch"))
        .ok()
        .and_then(|value| value.dyn_into::<Function>().ok())
        .ok_or_else(|| "no global fetch".to_owned())?;
    let promise = fetch
        .call1(&global, &JsValue::from_str(url))
        .map_err(|_| format!("fetch({url}) threw"))?;
    let response = await_promise(&promise)
        .await
        .map_err(|error| format!("fetch({url}) rejected: {error}"))?;
    let status = Reflect::get(&response, &JsValue::from_str("status"))
        .ok()
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0) as u32;
    if status != 0 && !(200..300).contains(&status) {
        return Err(format!("fetch({url}) HTTP {status}"));
    }
    let text_fn = Reflect::get(&response, &JsValue::from_str("text"))
        .ok()
        .and_then(|value| value.dyn_into::<Function>().ok())
        .ok_or_else(|| "response has no text()".to_owned())?;
    let promise = text_fn
        .call0(&response)
        .map_err(|_| "text() threw".to_owned())?;
    let value = await_promise(&promise)
        .await
        .map_err(|_| "text() rejected".to_owned())?;
    let text = value
        .as_string()
        .ok_or_else(|| format!("module body for {url} is neither source nor a namespace"))?;
    namespace_to_payload(url, JsValue::from_str(&text), module_type)
}

async fn fetch_module(
    url: &str,
    referrer: &str,
    module_type: Option<&str>,
) -> Result<FetchedModule, String> {
    if let Some(hook) = internal_hook("fetchModuleSource") {
        return fetch_via_hook(&hook, url, referrer, module_type).await;
    }
    fetch_via_fetch(url, module_type).await
}

type PrefetchFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;

type SourceMap = HashMap<ModuleKey, CachedSource>;

fn cached_from_payload(url: &str, payload: FetchedModule) -> Result<CachedSource, String> {
    match payload {
        FetchedModule::Source(text) => Ok(CachedSource::Source(text)),
        FetchedModule::Json(text) => Ok(CachedSource::Json(text)),
        FetchedModule::Text(text) => Ok(CachedSource::Text(text)),
        FetchedModule::Namespace => Err(format!(
            "module body for {url} is neither source nor a namespace"
        )),
    }
}

fn encode_cached_source(source: &CachedSource) -> JsValue {
    let (kind, payload) = match source {
        CachedSource::NativeNamespace(namespace) => ("ns", namespace.clone()),
        CachedSource::Source(text) => ("source", JsValue::from_str(text)),
        CachedSource::Json(text) => ("json", JsValue::from_str(text)),
        CachedSource::Text(text) => ("text", JsValue::from_str(text)),
    };
    Array::of2(&JsValue::from_str(kind), &payload).into()
}

fn decode_cached_source(value: JsValue) -> Result<CachedSource, String> {
    let array: Array = value
        .dyn_into()
        .map_err(|_| "module load returned a non-array".to_owned())?;
    let kind = array.get(0).as_string().unwrap_or_default();
    let payload = array.get(1);
    let text = || {
        payload
            .as_string()
            .ok_or_else(|| "module load payload is not a string".to_owned())
    };
    match kind.as_str() {
        "ns" => Ok(CachedSource::NativeNamespace(payload)),
        "source" => Ok(CachedSource::Source(text()?)),
        "json" => Ok(CachedSource::Json(text()?)),
        "text" => Ok(CachedSource::Text(text()?)),
        other => Err(format!("unknown module load kind {other}")),
    }
}

async fn await_source_promise(promise: Promise) -> Result<CachedSource, String> {
    let value = wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(|error| rejection_text(&error))?;
    decode_cached_source(value)
}

async fn load_source_once(
    url: &str,
    referrer: &str,
    module_type: Option<&str>,
    allow_native: bool,
) -> Result<CachedSource, String> {
    if allow_native {
        if let Some(namespace) = try_native_import(url, module_type).await {
            return Ok(CachedSource::NativeNamespace(namespace));
        }
    }
    let payload = fetch_module(url, referrer, module_type).await?;
    cached_from_payload(url, payload)
}

enum LoadPlan {
    Cached(CachedSource),
    Pending(Promise),
    Start,
}

async fn load_source_shared(
    url: String,
    referrer: String,
    module_type: Option<String>,
    allow_native: bool,
) -> Result<CachedSource, String> {
    let key = (url.clone(), module_type.clone());
    let plan = try_with_module_state(|state| {
        if let Some(source) = state.sources.get(&key) {
            return LoadPlan::Cached(source.clone());
        }
        if let Some(promise) = state.source_inflight.get(&key) {
            return LoadPlan::Pending(promise.clone());
        }
        LoadPlan::Start
    })
    .unwrap_or(LoadPlan::Start);
    match plan {
        LoadPlan::Cached(source) => return Ok(source),
        LoadPlan::Pending(promise) => return await_source_promise(promise).await,
        LoadPlan::Start => {}
    }
    let task_key = key.clone();
    let promise = wasm_bindgen_futures::future_to_promise(AssertUnwindSafe(async move {
        let outcome = load_source_once(&url, &referrer, module_type.as_deref(), allow_native).await;
        try_with_module_state(|state| {
            state.source_inflight.remove(&task_key);
            if let Ok(source) = &outcome {
                state.sources.insert(task_key.clone(), source.clone());
            }
        });
        match outcome {
            Ok(source) => Ok(encode_cached_source(&source)),
            Err(message) => Err(JsValue::from_str(&message)),
        }
    }));
    let _ = try_with_module_state(|state| {
        state.source_inflight.insert(key.clone(), promise.clone());
    });
    await_source_promise(promise).await
}

fn prepare_requests(
    url: &str,
    module_type: Option<&str>,
    source: &str,
) -> Result<RequestList, String> {
    let key = (url.to_owned(), module_type.map(str::to_owned));
    let cached = try_with_module_state(|state| state.requests.get(&key).cloned()).flatten();
    if let Some(requests) = cached {
        return Ok(requests);
    }
    let info = with_page_realm(|vm, host, shared| {
        let prepared = try_with_module_state(|state| {
            let hooks: &mut dyn wind::host::HostHooks<Vm> = host;
            state
                .runtime
                .prepare_source(vm, hooks, url, module_type, source)
                .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))
        })
        .ok_or_else(RuntimeError::busy)?;
        prepared
    })
    .map_err(|error| error.stack)?;
    let requests: RequestList = info
        .requests
        .into_iter()
        .map(|request| (request.specifier, request.mod_type))
        .collect();
    let _ = try_with_module_state(|state| {
        state.requests.insert(key, requests.clone());
    });
    Ok(requests)
}

fn resolve_key(referrer: Option<&str>, specifier: &str, module_type: Option<&str>) -> ResolveKey {
    (
        referrer.map(str::to_owned),
        specifier.to_owned(),
        module_type.map(str::to_owned),
    )
}

fn resolve_cached(
    referrer: Option<&str>,
    specifier: &str,
    module_type: Option<&str>,
) -> Result<String, String> {
    let key = resolve_key(referrer, specifier, module_type);
    let cached = try_with_module_state(|state| state.resolved.get(&key).cloned()).flatten();
    if let Some(resolved) = cached {
        return Ok(resolved);
    }
    let resolved = resolve_module(specifier, referrer, module_type)?;
    let _ = try_with_module_state(|state| {
        state.resolved.insert(key, resolved.clone());
    });
    Ok(resolved)
}

fn prefetch<'a>(
    url: String,
    referrer: String,
    module_type: Option<String>,
    map: &'a mut SourceMap,
    seen: &'a mut HashSet<ModuleKey>,
    depth: u32,
) -> PrefetchFuture<'a> {
    Box::pin(async move {
        let key = (url.clone(), module_type.clone());
        if !seen.insert(key.clone()) || depth > 64 {
            return Ok(());
        }
        let loaded =
            load_source_shared(url.clone(), referrer, module_type.clone(), depth > 0).await?;
        let requests = match &loaded {
            CachedSource::Source(source) => prepare_requests(&url, module_type.as_deref(), source)?,
            _ => RequestList::new(),
        };
        map.insert(key, loaded);
        for (specifier, dep_type) in requests {
            let resolved = resolve_cached(Some(&url), &specifier, dep_type.as_deref())?;
            prefetch(resolved, url.clone(), dep_type, map, seen, depth + 1).await?;
        }
        Ok(())
    })
}

struct CacheLoader<'a> {
    sources: &'a HashMap<ModuleKey, ModuleSource>,
    resolved: &'a HashMap<ResolveKey, String>,
}

impl ModuleSourceLoader for CacheLoader<'_> {
    fn resolve_specifier(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
        mod_type: Option<&str>,
    ) -> Result<String, JsError> {
        if let Some(resolved) = self
            .resolved
            .get(&resolve_key(referrer, specifier, mod_type))
        {
            return Ok(resolved.clone());
        }
        resolve_module(specifier, referrer, mod_type)
            .map_err(|message| JsError::new(ErrorKind::TypeError, message))
    }

    fn load_source(&mut self, url: &str, mod_type: Option<&str>) -> Result<ModuleSource, JsError> {
        let key = (url.to_owned(), mod_type.map(str::to_owned));
        self.sources.get(&key).cloned().ok_or_else(|| {
            JsError::new(
                ErrorKind::TypeError,
                format!("module refused for {url}: missing source"),
            )
        })
    }
}

fn define_module_tag(object: &Object) {
    let descriptor = Object::new();
    let value = JsValue::from_str("Module");
    let enumerable = JsValue::FALSE;
    if Reflect::set(&descriptor, &JsValue::from_str("value"), &value).is_err() {
        return;
    }
    if Reflect::set(&descriptor, &JsValue::from_str("enumerable"), &enumerable).is_err() {
        return;
    }
    let tag: JsValue = js_sys::Symbol::to_string_tag().into();
    let _ = Reflect::define_property(object, &tag, &descriptor);
}

fn convert_namespace(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    shared: &SharedRef,
    namespace: Value,
) -> Result<JsValue, RuntimeError> {
    let keys = wind::vm::own_enumerable_keys(vm, host, namespace)
        .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
    let object = Object::new();
    for key in keys {
        let value = wind::vm::get_element(vm, host, namespace, key)
            .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
        let key_js = convert_out(vm, shared, key);
        let value_js = convert_out(vm, shared, value);
        let _ = Reflect::set(&object, &key_js, &value_js);
    }
    define_module_tag(&object);
    let _ = vm.reclaim_atoms(64);
    Ok(object.into())
}

enum ImportStep {
    Done(JsValue),
    Waiting(Array),
}

async fn import_entry(
    resolved: String,
    referrer_url: String,
    module_type: Option<String>,
) -> Result<JsValue, String> {
    if let Some(namespace) = try_native_import(&resolved, module_type.as_deref()).await {
        return Ok(namespace);
    }
    let mut map = SourceMap::new();
    let mut seen = HashSet::new();
    prefetch(
        resolved.clone(),
        referrer_url,
        module_type.clone(),
        &mut map,
        &mut seen,
        0,
    )
    .await?;

    let entry_url = resolved.clone();
    let entry_type = module_type.clone();
    let id = with_page_realm(|vm, host, shared| {
        let mut converted = HashMap::with_capacity(map.len());
        for (key, source) in map {
            converted.insert(key, source.into_module_source(vm, shared));
        }
        let started = try_with_module_state(|state| {
            let ModuleState {
                runtime, resolved, ..
            } = state;
            let resolved: &HashMap<ResolveKey, String> = resolved;
            let mut loader = CacheLoader {
                sources: &converted,
                resolved,
            };
            let hooks: &mut dyn wind::host::HostHooks<Vm> = host;
            runtime
                .start_import(
                    vm,
                    Some(hooks),
                    &mut loader,
                    &entry_url,
                    entry_type.as_deref(),
                )
                .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))
        })
        .ok_or_else(RuntimeError::busy)?;
        started
    })
    .map_err(|error| error.stack)?;

    loop {
        let step = with_page_realm(|vm, host, shared| {
            drain_in(vm, host, Value::UNDEFINED)
                .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))?;
            let empty = HashMap::new();
            let polled = try_with_module_state(|state| {
                let ModuleState {
                    runtime, resolved, ..
                } = state;
                let resolved: &HashMap<ResolveKey, String> = resolved;
                let mut loader = CacheLoader {
                    sources: &empty,
                    resolved,
                };
                let hooks: &mut dyn wind::host::HostHooks<Vm> = host;
                runtime
                    .poll_import(vm, Some(hooks), &mut loader, id)
                    .map_err(|error| RuntimeError::from_js(&error, None, Some(shared)))
            })
            .ok_or_else(RuntimeError::busy)?;
            match polled? {
                ImportProgress::Done(namespace) => Ok(ImportStep::Done(convert_namespace(
                    vm, host, shared, namespace,
                )?)),
                ImportProgress::Waiting(promises) => {
                    if promises.is_empty() {
                        return Err(RuntimeError::from_js(
                            &wind::error::JsError::new(
                                wind::error::ErrorKind::InternalError,
                                "module evaluation is still waiting on pending promises",
                            ),
                            None,
                            Some(shared),
                        ));
                    }
                    let list = Array::new();
                    for promise in promises {
                        list.push(&convert_out(vm, shared, promise));
                    }
                    Ok(ImportStep::Waiting(list))
                }
            }
        });
        match step {
            Ok(ImportStep::Done(value)) => return Ok(value),
            Err(error) => return Err(error.stack),
            Ok(ImportStep::Waiting(list)) => {
                let waiters = Array::new();
                for index in 0..list.length() {
                    waiters.push(&Promise::resolve(&list.get(index)));
                }
                let race: JsValue = Promise::race(&waiters.into()).into();
                let _ = await_promise(&race).await;
            }
        }
    }
}

pub(crate) fn spawn_import(
    specifier: String,
    referrer_url: String,
    module_type: Option<String>,
) -> Promise {
    let resolved = match resolve_module(&specifier, Some(&referrer_url), module_type.as_deref()) {
        Ok(resolved) => resolved,
        Err(message) => {
            return wasm_bindgen_futures::future_to_promise(AssertUnwindSafe(async move {
                Err(JsValue::from_str(&message))
            }));
        }
    };
    let key = (resolved.clone(), module_type.clone());
    enum Plan {
        Cached(JsValue),
        Pending(Promise),
        Start,
    }
    let plan = try_with_module_state(|state| {
        if let Some(namespace) = state.namespaces.get(&key) {
            return Plan::Cached(namespace.clone());
        }
        if let Some(promise) = state.inflight.get(&key) {
            return Plan::Pending(promise.clone());
        }
        Plan::Start
    })
    .unwrap_or(Plan::Start);
    match plan {
        Plan::Cached(namespace) => Promise::resolve(&namespace),
        Plan::Pending(promise) => promise,
        Plan::Start => {
            let task_key = key.clone();
            let promise = wasm_bindgen_futures::future_to_promise(AssertUnwindSafe(async move {
                let cached =
                    try_with_module_state(|state| state.namespaces.get(&task_key).cloned())
                        .flatten();
                let outcome = match cached {
                    Some(namespace) => Ok(namespace),
                    None => import_entry(resolved, referrer_url, module_type).await,
                };
                let final_outcome: Result<JsValue, String> = match try_with_module_state(|state| {
                    state.inflight.remove(&task_key);
                    match state.namespaces.get(&task_key).cloned() {
                        Some(existing) => Ok(existing),
                        None => match &outcome {
                            Ok(namespace) => {
                                state.namespaces.insert(task_key.clone(), namespace.clone());
                                Ok(namespace.clone())
                            }
                            Err(message) => Err(message.clone()),
                        },
                    }
                }) {
                    Some(result) => result,
                    None => outcome,
                };
                final_outcome.map_err(|message| JsValue::from_str(&message))
            }));
            let _ = try_with_module_state(|state| {
                state.inflight.insert(key.clone(), promise.clone());
            });
            promise
        }
    }
}
