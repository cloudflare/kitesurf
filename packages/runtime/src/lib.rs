// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `runtime`: Drop-V8 page runtime — Wind JS engine + Rust DOM Traits over Wave
//! (`wave-dom`, `wave-layout`, `wave-paint`, `wave-text`) in one Wasm module.
//! Zero JS `dom-shim`, zero `wasm-bindgen` glue. Untouched Wave DOM nodes cost 0 B in Wind;
//! touched nodes cost 32 B (`SlabClass::Class0`).

pub mod binding_macros;
pub mod cdp;
pub mod cssom;
pub mod dom_bindings;
pub mod events;
pub mod idl;
pub mod observers;
pub mod resources;
pub mod state;
pub mod strings;
pub mod traits;
pub mod web_apis;

#[cfg(target_arch = "wasm32")]
mod small_alloc;

#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOCATOR: small_alloc::WaveWindAlloc = small_alloc::WaveWindAlloc;

use std::cell::RefCell;
use std::rc::Rc;

use markup5ever::LocalName;
use rustc_hash::FxHashSet;
use url::Url;
use wave_dom::{NodeId, NodeKind};
use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::{HostHooks, PropDesc};
use wind::realm::Realm;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::events::{EventRegistry, TargetKey};
use crate::state::{
    StateGuard, TimerQueue, WaveWindHost, WaveWindState, install_ctor, install_data, make_proto,
    type_error, with_state, with_state_mut,
};
use crate::traits::{WaveCharacterData, WaveDocument, WaveElement, WaveNode, WavePage};

#[derive(Default)]
struct ScriptState {
    started: FxHashSet<u32>,
    deferred: FxHashSet<u32>,
}

thread_local! {
    static SCRIPT_STATE: RefCell<ScriptState> = RefCell::new(ScriptState::default());
    static LATE_INSTALL_FN: RefCell<Vec<LateInstallFn>> = const { RefCell::new(Vec::new()) };
}

pub(crate) type LateInstallFn = fn(&mut Vm, &mut dyn HostHooks<Vm>);

pub(crate) fn register_late_install(f: LateInstallFn) {
    LATE_INSTALL_FN.with(|slot| {
        let mut installs = slot.borrow_mut();
        let addr = f as usize;
        if !installs.iter().any(|existing| *existing as usize == addr) {
            installs.push(f);
        }
    });
}

fn parse_page_url(url_str: &str) -> Url {
    Url::parse(url_str).unwrap_or_else(|_| Url::parse("about:blank").expect("valid about:blank"))
}

/// Draws the instance hash seed from the platform CSPRNG.
fn hash_seed_source() -> u64 {
    let mut bytes = [0u8; 8];
    getrandom::getrandom(&mut bytes).expect("platform CSPRNG unavailable for hash seed");
    u64::from_le_bytes(bytes)
}

/// Installs the Wind hash seed source before the first realm is built.
fn ensure_seed_source() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| wind::set_seed_source(hash_seed_source));
}

fn script_started(node: NodeId) -> bool {
    SCRIPT_STATE.with(|state| state.borrow().started.contains(&node.raw()))
}

fn script_deferred(node: NodeId) -> bool {
    SCRIPT_STATE.with(|state| state.borrow().deferred.contains(&node.raw()))
}

pub(crate) fn mark_script_started(node: NodeId) {
    SCRIPT_STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.deferred.remove(&node.raw());
        state.started.insert(node.raw());
    });
}

fn mark_script_deferred(node: NodeId) {
    SCRIPT_STATE.with(|state| {
        state.borrow_mut().deferred.insert(node.raw());
    });
}

fn clear_started_scripts() {
    SCRIPT_STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.started.clear();
        state.deferred.clear();
    });
}

enum SyncScript {
    Inline(String),
    External,
    Empty,
    Skip,
}

fn sync_script_info(node: NodeId) -> SyncScript {
    with_state(|s| {
        let page = &s.page;
        if page.node_type(node) != 1 {
            return SyncScript::Skip;
        }
        if !page.namespace(node).is_some_and(|ns| ns.is_html()) {
            return SyncScript::Skip;
        }
        if !page.local_name(node).is_some_and(|name| {
            let s: &str = name.as_ref();
            s == "script"
        }) {
            return SyncScript::Skip;
        }
        if page.has_attribute(node, &LocalName::from("nomodule")) {
            return SyncScript::Skip;
        }
        let stype = page
            .get_attribute(node, &LocalName::from("type"))
            .map(|(_, v)| v.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if !stype.is_empty()
            && !matches!(
                stype.as_str(),
                "text/javascript"
                    | "application/javascript"
                    | "application/ecmascript"
                    | "text/ecmascript"
                    | "module"
            )
        {
            return SyncScript::Skip;
        }
        if page.get_attribute(node, &LocalName::from("src")).is_some() {
            return SyncScript::External;
        }
        let mut text = String::new();
        let mut child = page.first_child(node);
        while let Some(c) = child {
            if page.node_type(c) == 3
                && let Some(data) = page.data(c)
            {
                text.push_str(data);
            }
            child = page.next_sibling(c);
        }
        let code = clean_xhtml_script(&text);
        if code.trim().is_empty() {
            SyncScript::Empty
        } else {
            SyncScript::Inline(code)
        }
    })
}

fn document_order_path(page: &crate::traits::WavePage, node: NodeId) -> Vec<u32> {
    let mut path = Vec::new();
    let mut cur = Some(node);
    while let Some(id) = cur {
        let mut index = 0u32;
        let mut sibling = page.prev_sibling(id);
        while let Some(prev) = sibling {
            index = index.saturating_add(1);
            sibling = page.prev_sibling(prev);
        }
        path.push(index);
        cur = page.parent_node(id);
    }
    path.reverse();
    path
}

fn sort_scripts_document_order(batch: &mut [NodeId]) {
    if batch.len() < 2 {
        return;
    }
    let mut keyed: Vec<(Vec<u32>, NodeId)> = with_state(|s| {
        batch
            .iter()
            .map(|&node| (document_order_path(&s.page, node), node))
            .collect()
    });
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    for (slot, (_, node)) in batch.iter_mut().zip(keyed) {
        *slot = node;
    }
}

/// Executes inline post-connection `<script>` elements queued by DOM insertion operations.
pub(crate) fn run_sync_scripts(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let (has_fresh, has_started) = SCRIPT_STATE.with(|state| {
        let state = state.borrow();
        with_state(|s| {
            let mut has_fresh = false;
            let mut has_started = false;
            for node in &s.pending_scripts {
                let raw = node.raw();
                if state.started.contains(&raw) {
                    has_started = true;
                } else if !state.deferred.contains(&raw) {
                    has_fresh = true;
                }
            }
            (has_fresh, has_started)
        })
    });
    if !has_fresh {
        if has_started {
            SCRIPT_STATE.with(|state| {
                let state = state.borrow();
                with_state_mut(|s| {
                    s.pending_scripts
                        .retain(|node| !state.started.contains(&node.raw()));
                });
            });
        }
        return;
    }
    let mut batch: Vec<NodeId> = with_state_mut(|s| std::mem::take(&mut s.pending_scripts));
    sort_scripts_document_order(&mut batch);
    let mut deferred: Vec<NodeId> = Vec::new();
    for node in batch {
        if script_started(node) {
            continue;
        }
        if script_deferred(node) {
            deferred.push(node);
            continue;
        }
        if !with_state(|s| s.page.is_connected(node)) {
            continue;
        }
        match sync_script_info(node) {
            SyncScript::Inline(code) => {
                mark_script_started(node);
                with_state_mut(|s| s.current_script = Some(node));
                let res = vm.eval_source_named(host, &code, Some("<inline>"));
                with_state_mut(|s| s.current_script = None);
                if let Err(err) = res {
                    with_state_mut(|s| s.errors.push(format!("<inline>: {err:?}")));
                }
                if with_state(|s| !s.pending_scripts.is_empty()) {
                    run_sync_scripts(vm, host);
                }
            }
            SyncScript::External => {
                mark_script_deferred(node);
                deferred.push(node);
            }
            SyncScript::Empty | SyncScript::Skip => {}
        }
    }
    if !deferred.is_empty() {
        with_state_mut(|s| {
            let existing = std::mem::take(&mut s.pending_scripts);
            deferred.extend(existing);
            s.pending_scripts = deferred;
        });
    }
}

fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn strip_script_closer(rest: &str) -> String {
    let trimmed = rest.trim_end();
    for closer in ["//]]>", "/*]]>*/", "*/]]>", "]]>"] {
        if let Some(body) = trimmed.strip_suffix(closer) {
            return body.to_owned();
        }
    }
    trimmed.to_owned()
}

fn clean_xhtml_script(text: &str) -> String {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("//<![CDATA[") {
        return strip_script_closer(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("/*<![CDATA[*/") {
        return strip_script_closer(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("<![CDATA[") {
        return strip_script_closer(rest);
    }
    text.to_owned()
}

fn js_mutation_record_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn install_mutation_record(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "MutationRecord", proto, js_mutation_record_ctor);
    crate::state::declare_private_global(vm, "__ks_mutation_record_proto", Value::from_object(proto));
}

fn event_object_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<String>, JsError> {
    if !value.is_object() {
        return Ok(None);
    }
    let atom = vm.intern("toString");
    let func = wind::vm::get_property(vm, host, value, atom)?;
    if !wind::vm::is_callable(vm, func) {
        return Ok(None);
    }
    let result = vm.call_value(func, value, &[], host)?;
    if result.is_object() {
        return Ok(None);
    }
    Ok(Some(strings::with_js_str(vm, result, |s| s.to_owned())))
}

fn js_to_string_for_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<String, JsError> {
    if value.is_string() || value.is_number() || value.is_bool() || value.is_nullish() {
        return Ok(strings::with_js_str(vm, value, |s| s.to_owned()));
    }
    if let Some(text) = event_object_to_string(vm, host, value)? {
        return Ok(text);
    }
    let atom = vm.intern("String");
    let string_ctor = vm
        .global_binding(atom)
        .map(|binding| binding.value)
        .unwrap_or(Value::UNDEFINED);
    if wind::vm::is_callable(vm, string_ctor) {
        let result = vm.call_value(string_ctor, Value::UNDEFINED, &[value], host)?;
        return Ok(strings::with_js_str(vm, result, |s| s.to_owned()));
    }
    Ok(strings::with_js_str(vm, value, |s| s.to_owned()))
}

fn event_init_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
) -> Result<bool, JsError> {
    if !init.is_object() {
        return Ok(false);
    }
    let atom = vm.intern(name);
    let value = wind::vm::get_property(vm, host, init, atom)?;
    if value.is_undefined() {
        return Ok(false);
    }
    Ok(crate::binding_macros::js_to_bool(vm, value))
}

fn js_event_is_trusted_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(obj) = this.as_object() else {
        return Err(type_error("Illegal invocation"));
    };
    let atom = vm.private_atom("__ks_isTrusted");
    let flag = wind::vm::get_property(vm, host, Value::from_object(obj), atom)?;
    if flag.is_undefined() {
        return Ok(Value::FALSE);
    }
    Ok(bool_value(crate::binding_macros::js_to_bool(vm, flag)))
}

fn event_is_trusted_getter_value(vm: &mut Vm) -> Value {
    if let Some(value) = crate::state::private_global(vm, "__ks_event_is_trusted_getter")
        && value.is_object()
    {
        return value;
    }
    let name_atom = vm.intern("get isTrusted");
    let func = vm.register_native(name_atom, js_event_is_trusted_get);
    crate::state::declare_private_global(vm, "__ks_event_is_trusted_getter", func);
    func
}

fn define_own_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    name: &str,
    get: Value,
    set: Option<Value>,
) {
    let key = strings::intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(get),
        set,
        enumerable: Some(true),
        configurable: Some(false),
    };
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(obj), key, &desc);
}

fn js_event_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let constructed = this
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::NativeFn);
    if !constructed {
        return Err(type_error(
            "Failed to construct 'Event': Please use the 'new' operator.",
        ));
    }
    if args.is_empty() {
        return Err(type_error(
            "Failed to construct 'Event': 1 argument required, but only 0 present.",
        ));
    }
    let event_type = js_to_string_for_event(vm, host, args[0])?;
    let init = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let bubbles = event_init_bool(vm, host, init, "bubbles")?;
    let cancelable = event_init_bool(vm, host, init, "cancelable")?;
    let composed = event_init_bool(vm, host, init, "composed")?;
    let event = web_apis::create_event_obj(vm, host, "Event", &event_type, bubbles, cancelable);
    let Some(obj) = event.as_object() else {
        return Ok(event);
    };
    let getter = event_is_trusted_getter_value(vm);
    define_own_accessor(vm, host, obj, "isTrusted", getter, None);
    install_data(
        vm,
        host,
        obj,
        "composed",
        bool_value(composed),
        true,
        false,
        true,
    );
    let now = with_state(|s| s.timers.now_ms);
    let stamp = if now > 0.0 { now } else { 1.0 };
    install_data(
        vm,
        host,
        obj,
        "timeStamp",
        Value::from_number(stamp),
        true,
        false,
        true,
    );
    Ok(event)
}

fn install_event_constructor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(proto) = with_state(|s| s.protos.event) else {
        return;
    };
    let ctor = install_ctor(vm, host, "Event", proto, js_event_ctor);
    for (name, value) in [
        ("NONE", 0),
        ("CAPTURING_PHASE", 1),
        ("AT_TARGET", 2),
        ("BUBBLING_PHASE", 3),
    ] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }
    install_data(
        vm,
        host,
        ctor,
        "length",
        Value::from_i32(1),
        false,
        false,
        true,
    );
}

fn install_js_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    install_mutation_record(vm, host);
    install_event_constructor(vm, host);
    let installs: Vec<LateInstallFn> = LATE_INSTALL_FN.with(|slot| slot.borrow().clone());
    for install in installs {
        install(vm, host);
    }
}

/// Scripts at least this large run a full trim collection before and after execution so compile
/// and runtime garbage does not grow Wasm linear memory.
const LARGE_SCRIPT_BYTES: usize = 64 * 1024;
/// `eval_js` runs a trim collection when one expression allocates at least this many objects.
const GC_EVAL_ALLOCS: u64 = 2048;
/// `load_page` runs a trim collection after paint when scripts allocate more than this.
const LOAD_PAGE_GC_ALLOCS: u64 = 2048;
/// Timer steps drained by one `eval_js` call that count as heap churn.
const GC_EVAL_TIMER_STEPS: usize = 64;
/// `WASM_LAST_RESULT` buffers above this size are dropped before the next export writes a result.
const LAST_RESULT_KEEP_BYTES: usize = 64 * 1024;
/// Cached non-image/non-font preloads above this size are dropped after a page finish load.
const PRELOAD_KEEP_BYTES: usize = 64 * 1024;

/// High-level page runtime combining one Wind `Realm` + one `WaveWindState`.
pub struct WaveWindEngine {
    pub realm: Realm,
    pub state: Rc<RefCell<WaveWindState>>,
}

/// Telemetry snapshot for benchmarking & comparing against Wave + V8 + `dom-shim`.
#[derive(Clone, Debug, Default)]
pub struct PageMetrics {
    pub title: String,
    pub dom_nodes: usize,
    pub reflectors_live: usize,
    pub reflectors_allocated: u64,
    pub reflectors_swept: u64,
    pub listener_nodes: usize,
    pub dom_ops: u64,
    pub selector_cache_hits: u64,
    pub selector_cache_misses: u64,
    pub attr_cache_hits: u64,
    pub attr_cache_misses: u64,
    pub layout_runs: u64,
    pub paint_runs: u64,
    pub ksc0_bytes: usize,
    pub ksc0_ops: u32,
    pub wind_alloc_count: u64,
    pub wind_gc_count: u64,
    pub scripts_executed: usize,
    pub console_logs: usize,
    pub errors: Vec<String>,
}

impl WaveWindEngine {
    /// Creates a fresh Wind realm with all Rust DOM Traits + Web APIs installed directly on Wind.
    pub fn new(width: f32, height: f32) -> Result<Self, JsError> {
        ensure_seed_source();
        Self::from_realm(Realm::new()?, width, height)
    }

    /// Creates an unprimed realm for build-time memory snapshotting so runtime `rt_init`
    /// still triggers V8 Liftoff->TurboFan tier-up of `Vm::run_u32`.
    fn new_for_snapshot(width: f32, height: f32) -> Result<Self, JsError> {
        Self::from_realm(Realm::new_for_preinit()?, width, height)
    }

    fn from_realm(mut realm: Realm, width: f32, height: f32) -> Result<Self, JsError> {
        let state = Rc::new(RefCell::new(WaveWindState::new(
            &mut realm.vm,
            width,
            height,
        )));
        let mut host = WaveWindHost::new(Rc::clone(&state));
        {
            let _guard = StateGuard::enter(&state);
            dom_bindings::install(&mut realm.vm, &mut host);
            cssom::install(&mut realm.vm, &mut host);
            observers::install(&mut realm.vm, &mut host);
            web_apis::install(&mut realm.vm, &mut host);
            install_js_overrides(&mut realm.vm, &mut host);
            idl::apply_webidl_metadata(&mut realm.vm, &mut host);
        }
        Ok(Self { realm, state })
    }

    /// Registers an offline/preloaded subresource (`url -> response`) for hermetic page runs.
    pub fn preload_resource(
        &mut self,
        url: impl Into<String>,
        status: u16,
        content_type: impl Into<String>,
        body: Vec<u8>,
    ) {
        self.state
            .borrow_mut()
            .preload_owned(url.into(), status, content_type.into(), body);
    }

    /// Returns true when the exact same response is already stored for `url`.
    pub fn has_preloaded(
        &mut self,
        url: &str,
        status: u16,
        content_type: &str,
        body: &[u8],
    ) -> bool {
        let mut s = self.state.borrow_mut();
        if s.resources.matches_preloaded(url, content_type, body) {
            return true;
        }
        s.preloaded_resources
            .get(url)
            .is_some_and(|r| r.status == status && r.content_type == content_type && r.body == body)
    }

    /// Drops the previous page's DOM and per-page state so a new load starts clean.
    fn reset_page_state(&mut self, url_str: &str) {
        clear_started_scripts();
        {
            let mut s = self.state.borrow_mut();
            let viewport = s.page.doc.viewport();
            s.page = WavePage::new(viewport.width, viewport.height);
            s.page.doc.set_viewport(viewport);
            s.url = parse_page_url(url_str);
            s.ready_state = "loading";
            s.reflectors.clear();
            s.host_objs.clear_node_caches();
            s.events = EventRegistry::default();
            s.timers = TimerQueue::default();
            s.strings.clear_interned_cache();
            s.console_logs = Vec::new();
            s.console_entries = Vec::new();
            s.cookie_writes = Vec::new();
            s.binding_calls = Vec::new();
            s.pending_fetches = Vec::new();
            s.custom_elements = Default::default();
            s.pending_scripts = Vec::new();
            s.pending_links = Vec::new();
            s.pending_script_loads = Vec::new();
            s.pending_style_loads = Vec::new();
            s.pending_image_loads = Vec::new();
            s.dispatched_image_loads = Default::default();
            s.pending_style_hrefs = Vec::new();
            s.handled_style_nodes = Default::default();
            s.same_doc_navigations = Vec::new();
            s.pending_history_traversals = Vec::new();
            s.pending_xhrs = Vec::new();
            s.workers = Default::default();
            s.worker_events = Vec::new();
            s.pending_crypto = Vec::new();
            s.ws_events = Vec::new();
            s.ws_connections = Default::default();
            s.pointer_lock_element = None;
            s.last_mouse_pos = None;
            s.document_reopened = false;
            s.deferred_dom_ready = false;
            s.observers = Default::default();
            s.resources.begin_page();
            s.errors = Vec::new();
            s.history_stack = vec![(s.url.to_string(), Value::NULL)];
            s.history_index = 0;
        }
        crate::cdp::mutations::clear_mutations();
        crate::dom_bindings::canvas2d::clear_all_canvases();
        LAST_RECORDED_SCENE.with(|cell| *cell.borrow_mut() = Vec::new());
    }

    /// Navigates to `url_str` with `html`, loads external `<link rel="stylesheet">` and `<script>`
    /// resources from preloaded resources or the fetch hook, runs scripts, dispatches
    /// `DOMContentLoaded` + `load`, drains timers/microtasks, and runs Wave layout + KSC0 paint.
    pub fn load_page(
        &mut self,
        url_str: &str,
        html: &str,
        extra_css: &[&str],
        run_scripts: bool,
        paint: bool,
    ) -> PageMetrics {
        let mut host = WaveWindHost::new(Rc::clone(&self.state));
        {
            let _guard = StateGuard::enter(&self.state);
            self.reset_page_state(url_str);
            // Free the previous page's wrappers and script garbage before parsing the new document.
            let _ = self.realm.vm.collect_garbage(&mut host);
            self.state.borrow_mut().page.load_html(html, url_str);
        }
        self.finish_load_page(url_str, extra_css, run_scripts, paint)
    }

    /// Runs the post-parse half of a page load: stylesheets, scripts, events, layout and paint.
    fn finish_load_page(
        &mut self,
        url_str: &str,
        extra_css: &[&str],
        run_scripts: bool,
        paint: bool,
    ) -> PageMetrics {
        let mut host = WaveWindHost::new(Rc::clone(&self.state));
        let _guard = StateGuard::enter(&self.state);
        let _anim_guard = web_apis::LoadPageAnimGuard::enter();
        let page_url = parse_page_url(url_str);
        {
            let mut s = self.state.borrow_mut();
            if s.url != page_url {
                s.url = page_url;
                s.history_stack = vec![(s.url.to_string(), Value::NULL)];
                s.history_index = 0;
            }
        }
        let allocs_before = self.realm.vm.heap.alloc_count();
        let mut scripts_executed = 0usize;
        {
            let mut s = self.state.borrow_mut();
            let s = &mut *s;
            s.page.text = wave_text::TextContext::new();
            s.resources.apply_ua_fonts(&mut s.page.text.fonts);
            s.page.paint = wave_paint::DisplayListBuilder::new();
            for css in extra_css {
                s.page.add_stylesheet(css);
            }
        }

        // Load linked `<link rel="stylesheet" href="...">` stylesheets from preloaded resources.
        let linked_styles = self.collect_linked_stylesheets();
        for (node, href) in linked_styles {
            let fetched = self
                .state
                .borrow_mut()
                .take_script_or_stylesheet("GET", &href);
            if let Some(resp) = fetched
                && resp.status < 400
                && let Ok(css) = std::str::from_utf8(&resp.body)
            {
                let mut s = self.state.borrow_mut();
                s.page.doc.add_linked_stylesheet(node, css, None);
                s.page.mark_mutated();
            }
        }

        // Collect and execute `<script>` tags in document order.
        if run_scripts {
            self.install_bindings(&mut host);
            self.run_init_scripts(&mut host);
            let script_nodes = self.collect_scripts();
            if !script_nodes.is_empty() {
                dom_bindings::sync_named_properties(&mut self.realm.vm, &mut host);
            }
            for snode in script_nodes {
                if self.execute_script_node(snode, &mut host) {
                    scripts_executed += 1;
                }
            }

            // Execute scripts dynamically appended during initial execution (e.g. webpack chunks).
            for _ in 0..64 {
                let _ = self.dispatch_pending_links(&mut host);
                let next_batch: Vec<NodeId> = {
                    let mut s = self.state.borrow_mut();
                    std::mem::take(&mut s.pending_scripts)
                };
                if next_batch.is_empty() {
                    break;
                }
                for snode in next_batch {
                    if self.execute_script_node(snode, &mut host) {
                        scripts_executed += 1;
                    }
                }
            }
            let _ = self.dispatch_pending_links(&mut host);

            let has_deferred_scripts = !self.state.borrow().pending_script_loads.is_empty();
            if has_deferred_scripts {
                self.state.borrow_mut().deferred_dom_ready = true;
            } else {
                scripts_executed += self.finish_dom_ready(&mut host);
            }
        } else {
            self.state.borrow_mut().ready_state = "complete";
        }

        // Reclaim script/compile garbage and trim Wind arenas before layout and paint.
        let _ = self.realm.vm.collect_garbage(&mut host);

        {
            let mut s = self.state.borrow_mut();
            crate::resources::load_page_resources(&mut s);
            if paint {
                let WaveWindState {
                    page, resources, ..
                } = &mut *s;
                let _ksc0 = crate::resources::render_frame(page, resources);
            }
            release_large_preloads(&mut s);
        }
        if run_scripts
            && self
                .realm
                .vm
                .heap
                .alloc_count()
                .saturating_sub(allocs_before)
                > LOAD_PAGE_GC_ALLOCS
        {
            let _ = self.realm.vm.collect_garbage(&mut host);
        }

        self.snapshot_metrics(scripts_executed)
    }

    /// Evaluates an arbitrary JS script string in the page's Wind realm (like `Runtime.evaluate`).
    pub fn eval_js(&mut self, source: &str) -> Result<String, String> {
        let mut host = WaveWindHost::new(Rc::clone(&self.state));
        let _guard = StateGuard::enter(&self.state);
        let allocs_before = self.realm.vm.heap.alloc_count();
        let val = self
            .realm
            .vm
            .eval_source(source, &mut host)
            .map_err(|e| format!("{e:?}"))?;
        let out = strings::with_js_str(&self.realm.vm, val, |s| s.to_owned());
        let mut ran_scripts = 0usize;
        // Execute dynamic scripts queued by the expression (e.g. webpack chunk loads triggered by
        // a click handler). Each script drains its own microtasks; then flush timers once.
        for _ in 0..16 {
            let _ = self.dispatch_pending_links(&mut host);
            let scripts: Vec<NodeId> = {
                let mut s = self.state.borrow_mut();
                std::mem::take(&mut s.pending_scripts)
            };
            if scripts.is_empty() {
                break;
            }
            for snode in scripts {
                if self.execute_script_node(snode, &mut host) {
                    ran_scripts += 1;
                }
            }
        }
        let mut collected = false;
        if self
            .realm
            .vm
            .heap
            .alloc_count()
            .saturating_sub(allocs_before)
            >= GC_EVAL_ALLOCS
        {
            let _ = self.realm.vm.collect_garbage(&mut host);
            collected = true;
        }
        let timer_steps = web_apis::drain_timers_and_microtasks(
            &mut self.realm.vm,
            &mut host,
            2048,
            true,
            1000.0,
        )
        .unwrap_or(0);
        for _ in 0..16 {
            let _ = self.dispatch_pending_links(&mut host);
            let scripts: Vec<NodeId> = {
                let mut s = self.state.borrow_mut();
                std::mem::take(&mut s.pending_scripts)
            };
            if scripts.is_empty() {
                break;
            }
            for snode in scripts {
                if self.execute_script_node(snode, &mut host) {
                    ran_scripts += 1;
                }
            }
        }
        let churned = self
            .realm
            .vm
            .heap
            .alloc_count()
            .saturating_sub(allocs_before)
            >= GC_EVAL_ALLOCS;
        if ran_scripts > 0 || timer_steps >= GC_EVAL_TIMER_STEPS || (!collected && churned) {
            let _ = self.realm.vm.collect_garbage(&mut host);
        }
        Ok(out)
    }

    /// Runs Wave layout + KSC0 display-list paint and returns the raw KSC0 bytes.
    pub fn render_ksc0(&mut self) -> Vec<u8> {
        crate::resources::render_page_ksc0(&mut self.state.borrow_mut())
    }

    /// Triggers a Wind GC cycle to verify wrapper preservation & sweeping.
    pub fn force_gc(&mut self) {
        let mut host = WaveWindHost::new(Rc::clone(&self.state));
        let _guard = StateGuard::enter(&self.state);
        let _ = self.realm.vm.collect_garbage(&mut host);
    }

    pub fn snapshot_metrics(&self, scripts_executed: usize) -> PageMetrics {
        let s = self.state.borrow();
        PageMetrics {
            title: s.page.title(),
            dom_nodes: s.page.doc.live_node_count(),
            reflectors_live: s.reflectors.live_count,
            reflectors_allocated: s.reflectors.total_allocated,
            reflectors_swept: s.reflectors.total_swept,
            listener_nodes: s.events.listener_node_count(),
            dom_ops: s.page.dom_ops,
            selector_cache_hits: s.page.selector_cache_hits,
            selector_cache_misses: s.page.selector_cache_misses,
            attr_cache_hits: s.strings.attr_cache_hits,
            attr_cache_misses: s.strings.attr_cache_misses,
            layout_runs: s.page.layout_runs,
            paint_runs: s.page.paint_runs,
            ksc0_bytes: s.page.last_ksc0_bytes,
            ksc0_ops: s.page.last_ksc0_ops,
            wind_alloc_count: self.realm.vm.heap.alloc_count(),
            wind_gc_count: self.realm.vm.heap.gc_count(),
            scripts_executed,
            console_logs: s.console_entries.len(),
            errors: s.errors.clone(),
        }
    }

    fn install_bindings(&mut self, host: &mut WaveWindHost) {
        let names = self.state.borrow().binding_names.clone();
        if !names.is_empty() {
            crate::cdp::install_binding_functions(&mut self.realm.vm, host, &self.state, &names);
        }
    }

    fn run_init_scripts(&mut self, host: &mut WaveWindHost) {
        let scripts = self.state.borrow().init_scripts.clone();
        for (index, script) in scripts.iter().enumerate() {
            if let Some(json) = script.strip_prefix("__ksHistorySeed:") {
                let hook = crate::state::hooks_get(&mut self.realm.vm, host, "seedHistory");
                if wind::vm::is_callable(&self.realm.vm, hook) {
                    let arg = crate::strings::intern_js_str(&mut self.realm.vm, json);
                    let _ = self.realm.vm.call_value(
                        hook,
                        wind::value::Value::UNDEFINED,
                        &[arg],
                        host,
                    );
                }
                continue;
            }
            let name = format!("<init-{index}>");
            if let Err(err) = self.realm.vm.eval_source_named(host, script, Some(&name)) {
                self.state
                    .borrow_mut()
                    .errors
                    .push(format!("{name}: {err:?}"));
            }
        }
        if !scripts.is_empty() {
            let _ = web_apis::drain_timers_and_microtasks(&mut self.realm.vm, host, 64, false, 0.0);
        }
    }

    fn collect_linked_stylesheets(&self) -> Vec<(NodeId, String)> {
        let s = self.state.borrow();
        let root = s.page.document_root();
        let mut out = Vec::new();
        for node in s.page.get_elements_by_tag_name(root, "link") {
            let rel = s
                .page
                .get_attribute(node, &markup5ever::local_name!("rel"))
                .map(|(_, v)| v.to_owned())
                .unwrap_or_default();
            if rel
                .split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                && let Some((_, href)) = s
                    .page
                    .get_attribute(node, &markup5ever::local_name!("href"))
            {
                out.push((node, href.to_owned()));
            }
        }
        out
    }

    fn collect_scripts(&self) -> Vec<NodeId> {
        let s = self.state.borrow();
        let root = s.page.document_root();
        s.page.get_elements_by_tag_name(root, "script")
    }

    pub(crate) fn finish_dom_ready(&mut self, host: &mut WaveWindHost) -> usize {
        let mut scripts_executed = 0usize;
        // Transition readyState -> interactive -> dispatch DOMContentLoaded.
        self.state.borrow_mut().ready_state = "interactive";
        self.dispatch_doc_event("DOMContentLoaded", host);
        let _ = self.dispatch_pending_links(host);
        let _ = web_apis::drain_timers_and_microtasks(
            &mut self.realm.vm,
            host,
            256,
            false,
            web_apis::MAX_TIMER_ADVANCE_MS,
        );

        // Transition readyState -> complete -> dispatch window load.
        self.state.borrow_mut().ready_state = "complete";
        self.install_body_window_handlers(host);
        self.dispatch_window_event("load", host);
        let _ = self.dispatch_pending_links(host);

        // Drain bounded load tasks/rAF/MessageChannel (React scheduler, Vue nextTick, etc.).
        for _ in 0..8 {
            let mut ran_links = self.dispatch_pending_links(host);
            let ran =
                web_apis::drain_timers_and_microtasks(&mut self.realm.vm, host, 64, true, 100.0)
                    .unwrap_or(0);
            ran_links += self.dispatch_pending_links(host);
            let dynamic_scripts: Vec<NodeId> = {
                let mut s = self.state.borrow_mut();
                std::mem::take(&mut s.pending_scripts)
            };
            let mut ran_scripts = 0;
            for snode in dynamic_scripts {
                if self.execute_script_node(snode, host) {
                    scripts_executed += 1;
                    ran_scripts += 1;
                }
            }
            let pending_scripts = !self.state.borrow().pending_scripts.is_empty();
            if ran == 0 && ran_links == 0 && ran_scripts == 0 && !pending_scripts {
                break;
            }
        }
        scripts_executed
    }

    fn queue_async_script_load(&self, node: NodeId, src_url: &str, is_module: bool) -> bool {
        let mut s = self.state.borrow_mut();
        if !s.async_fetch_enabled {
            return false;
        }
        let resolved = state::resolve_against(s.page.doc.base_url(), src_url.trim());
        if resolved.is_empty() {
            return false;
        }
        if s.pending_script_loads
            .iter()
            .any(|load| load.node_raw == node.raw())
        {
            return true;
        }
        let id = s.next_resource_load_id + 1;
        s.next_resource_load_id = id;
        s.pending_script_loads.push(state::PendingResourceLoad {
            id,
            node_raw: node.raw(),
            url: resolved,
            is_module,
        });
        true
    }

    fn execute_script_node(&mut self, node: NodeId, host: &mut WaveWindHost) -> bool {
        let (script_type, src, inline_code) = {
            let s = self.state.borrow();
            if s.page.doc.links(node).map(|l| l.kind) != Some(NodeKind::Element) {
                return false;
            }
            // Modern browser semantics: `<script nomodule>` is parsed but never fetched or
            // executed (covers inline, external, module-type, and dynamically appended scripts).
            if s.page
                .has_attribute(node, &markup5ever::local_name!("nomodule"))
            {
                return false;
            }
            let stype = s
                .page
                .get_attribute(node, &markup5ever::local_name!("type"))
                .map(|(_, v)| v.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let src = s
                .page
                .get_attribute(node, &markup5ever::local_name!("src"))
                .map(|(_, v)| v.to_owned());
            let inline = if src.is_none() {
                s.page.text_content(node)
            } else {
                String::new()
            };
            (stype, src, inline)
        };

        // Ignore non-JS script types (e.g. application/json, application/ld+json, importmap).
        if !script_type.is_empty()
            && !matches!(
                script_type.as_str(),
                "text/javascript"
                    | "application/javascript"
                    | "application/ecmascript"
                    | "text/ecmascript"
                    | "module"
            )
        {
            return false;
        }

        let (code, name) = if let Some(src_url) = src {
            let resp = self
                .state
                .borrow_mut()
                .take_script_or_stylesheet("GET", &src_url);
            match resp {
                Some(r) if r.status < 400 => match String::from_utf8(r.body) {
                    Ok(text) => (text, src_url),
                    Err(_) => {
                        self.dispatch_node_event(node, "error", host);
                        return false;
                    }
                },
                None => {
                    if self.queue_async_script_load(node, &src_url, script_type == "module") {
                        return false;
                    }
                    self.dispatch_node_event(node, "error", host);
                    return false;
                }
                _ => {
                    self.dispatch_node_event(node, "error", host);
                    return false;
                }
            }
        } else {
            let cleaned = clean_xhtml_script(&inline_code);
            if cleaned.trim().is_empty() {
                return false;
            }
            (cleaned, "<inline>".to_owned())
        };

        let large = code.len() >= LARGE_SCRIPT_BYTES;
        let external = name != "<inline>";
        mark_script_started(node);
        self.state.borrow_mut().current_script = Some(node);
        if large {
            let _ = self.realm.vm.collect_garbage(host);
        }
        let res = self.realm.vm.eval_source_named(host, &code, Some(&name));
        drop(code);
        self.state.borrow_mut().current_script = None;

        if let Err(err) = res {
            self.state
                .borrow_mut()
                .errors
                .push(format!("{name}: {err:?}"));
        }
        let _ = self.dispatch_pending_links(host);
        let _ = web_apis::drain_timers_and_microtasks(
            &mut self.realm.vm,
            host,
            128,
            false,
            web_apis::MAX_TIMER_ADVANCE_MS,
        );
        let _ = self.dispatch_pending_links(host);

        // Fire `load` event on external script elements (webpack chunk loader relies on this!).
        if external {
            self.dispatch_node_event(node, "load", host);
            let _ = web_apis::drain_timers_and_microtasks(
                &mut self.realm.vm,
                host,
                128,
                false,
                web_apis::MAX_TIMER_ADVANCE_MS,
            );
        }
        if large {
            let _ = self.realm.vm.collect_garbage(host);
        }
        true
    }

    fn dispatch_node_event(&mut self, node: NodeId, event_type: &str, host: &mut WaveWindHost) {
        let target_val = self.state.borrow_mut().wrap_node(&mut self.realm.vm, node);
        let ev =
            web_apis::create_event_obj(&mut self.realm.vm, host, "Event", event_type, false, false);
        let _ = dom_bindings::dispatch_event_on(
            &mut self.realm.vm,
            host,
            TargetKey::Node(node),
            target_val,
            ev,
        );
    }

    fn dispatch_pending_links(&mut self, host: &mut WaveWindHost) -> usize {
        let links: Vec<NodeId> = {
            let mut s = self.state.borrow_mut();
            std::mem::take(&mut s.pending_links)
        };
        let count = links.len();
        for node in links {
            self.dispatch_node_event(node, "load", host);
        }
        count
    }

    fn dispatch_doc_event(&mut self, event_type: &str, host: &mut WaveWindHost) {
        let doc_root = self.state.borrow().page.document_root();
        let target_val = self
            .state
            .borrow_mut()
            .wrap_node(&mut self.realm.vm, doc_root);
        let ev =
            web_apis::create_event_obj(&mut self.realm.vm, host, "Event", event_type, true, false);
        let _ = dom_bindings::dispatch_event_on(
            &mut self.realm.vm,
            host,
            TargetKey::Node(doc_root),
            target_val,
            ev,
        );
    }

    fn dispatch_window_event(&mut self, event_type: &str, host: &mut WaveWindHost) {
        let win_val = Value::from_object(self.realm.vm.global_object.expect("global object"));
        let ev =
            web_apis::create_event_obj(&mut self.realm.vm, host, "Event", event_type, false, false);
        let _ = dom_bindings::dispatch_event_on(
            &mut self.realm.vm,
            host,
            TargetKey::Window,
            win_val,
            ev,
        );
    }

    fn install_body_window_handlers(&mut self, host: &mut WaveWindHost) {
        let Some(body) = self.state.borrow().page.body_element() else {
            return;
        };
        let attrs = [
            ("onload", "load"),
            ("onerror", "error"),
            ("onfocus", "focus"),
            ("onblur", "blur"),
            ("onscroll", "scroll"),
            ("onresize", "resize"),
        ];
        for (attr, event) in attrs {
            let body_text = {
                let s = self.state.borrow();
                s.page
                    .get_attribute(body, &markup5ever::LocalName::from(attr))
                    .map(|(_, value)| value.to_owned())
            };
            let Some(body_text) = body_text else {
                continue;
            };
            let atom = self.realm.vm.intern(event);
            if !self
                .state
                .borrow()
                .events
                .get_inline_handler(TargetKey::Window, atom)
                .is_nullish()
            {
                continue;
            }
            let source = format!("(function(event){{{body_text}}})");
            if let Ok(func) = self.realm.vm.eval_source(&source, host) {
                self.state
                    .borrow_mut()
                    .events
                    .set_inline_handler(TargetKey::Window, atom, func);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal single-Wasm C-ABI for the thin V8/workerd I/O shell (8 exports total,
// vs. 419 `#[wasm_bindgen]` exports + 337 KB glue JS in current Kitesurf!)
// ---------------------------------------------------------------------------

thread_local! {
    static WASM_ENGINE: RefCell<Option<WaveWindEngine>> = const { RefCell::new(None) };
    static WASM_PREPARED_ENGINE: RefCell<Option<WaveWindEngine>> = const { RefCell::new(None) };
    static WASM_LAST_RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static WASM_PARSE_STREAM: RefCell<Option<PendingParse>> = const { RefCell::new(None) };
    static LAST_RECORDED_SCENE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

const IFRAME_TAG: &[u8] = b"<iframe";
const IFRAME_TAG_LEN: usize = 7;
const IFRAME_TAIL_LEN: usize = IFRAME_TAG_LEN - 1;

/// Active streaming document parse for one `rt_parse_*` sequence.
struct PendingParse {
    url: String,
    stream: wave_dom::parse::ParseStream,
    has_iframe: bool,
    scan_tail: [u8; IFRAME_TAIL_LEN],
    scan_tail_len: usize,
}

fn contains_iframe_bytes(bytes: &[u8]) -> bool {
    let mut start = 0usize;
    while start + IFRAME_TAG_LEN <= bytes.len() {
        let Some(offset) = bytes[start..].iter().position(|&b| b == b'<') else {
            return false;
        };
        let at = start + offset;
        if at + IFRAME_TAG_LEN > bytes.len() {
            return false;
        }
        if bytes[at..at + IFRAME_TAG_LEN].eq_ignore_ascii_case(IFRAME_TAG) {
            return true;
        }
        start = at + 1;
    }
    false
}

fn scan_chunk_iframe(pending: &mut PendingParse, bytes: &[u8]) {
    if pending.has_iframe || bytes.is_empty() {
        return;
    }
    let tail_len = pending.scan_tail_len;
    let head_len = bytes.len().min(IFRAME_TAIL_LEN);
    let mut probe = [0u8; IFRAME_TAG_LEN * 2 - 2];
    probe[..tail_len].copy_from_slice(&pending.scan_tail[..tail_len]);
    probe[tail_len..tail_len + head_len].copy_from_slice(&bytes[..head_len]);
    let probe_len = tail_len + head_len;
    if contains_iframe_bytes(bytes)
        || (probe_len >= IFRAME_TAG_LEN && contains_iframe_bytes(&probe[..probe_len]))
    {
        pending.has_iframe = true;
        pending.scan_tail_len = 0;
        return;
    }
    if bytes.len() >= IFRAME_TAIL_LEN {
        pending
            .scan_tail
            .copy_from_slice(&bytes[bytes.len() - IFRAME_TAIL_LEN..]);
        pending.scan_tail_len = IFRAME_TAIL_LEN;
    } else {
        let mut merged = [0u8; IFRAME_TAG_LEN * 2 - 2];
        let merged_len = tail_len + bytes.len();
        merged[..tail_len].copy_from_slice(&pending.scan_tail[..tail_len]);
        merged[tail_len..merged_len].copy_from_slice(bytes);
        let start = merged_len.saturating_sub(IFRAME_TAIL_LEN);
        let new_len = merged_len - start;
        pending.scan_tail[..new_len].copy_from_slice(&merged[start..merged_len]);
        pending.scan_tail_len = new_len;
    }
}

impl WaveWindEngine {
    /// Tears down the previous page state and opens a streaming parse for `url_str`.
    fn begin_parse(&mut self, url_str: &str) -> PendingParse {
        let mut host = WaveWindHost::new(Rc::clone(&self.state));
        {
            let _guard = StateGuard::enter(&self.state);
            self.reset_page_state(url_str);
            let _ = self.realm.vm.collect_garbage(&mut host);
        }
        let (url, viewport) = {
            let s = self.state.borrow();
            (s.url.clone(), s.page.doc.viewport())
        };
        let url_string = url.to_string();
        let stream = wave_dom::parse::ParseStream::new(url, viewport, true, false);
        PendingParse {
            url: url_string,
            stream,
            has_iframe: false,
            scan_tail: [0; IFRAME_TAIL_LEN],
            scan_tail_len: 0,
        }
    }
}

/// Drops the previous result buffer when it is large enough that holding it wastes memory.
fn drop_large_last_result() {
    WASM_LAST_RESULT.with(|r| {
        let mut slot = r.borrow_mut();
        if slot.capacity() > LAST_RESULT_KEEP_BYTES {
            *slot = Vec::new();
        }
    });
}

fn store_last_result(mut bytes: Vec<u8>) {
    if bytes.capacity() > LAST_RESULT_KEEP_BYTES {
        bytes.shrink_to_fit();
    }
    WASM_LAST_RESULT.with(|r| {
        let mut slot = r.borrow_mut();
        if slot.capacity() > LAST_RESULT_KEEP_BYTES {
            *slot = Vec::new();
        }
        *slot = bytes;
    });
}

/// Keeps a recorded KSC0 frame outside the JSON result so `rt_take_last_scene` can hand it back
/// as raw bytes without base64 encoding.
pub(crate) fn store_last_scene(bytes: Vec<u8>) {
    LAST_RECORDED_SCENE.with(|cell| *cell.borrow_mut() = bytes);
}

#[unsafe(no_mangle)]
pub extern "C" fn rt_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// # Safety
/// `ptr` must point to `len` writable bytes allocated by `rt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        let _ = unsafe { Vec::from_raw_parts(ptr, 0, len) };
    }
}

/// Live bytes handed out by the slab allocator, for memory diagnostics.
#[unsafe(no_mangle)]
pub extern "C" fn rt_alloc_live_bytes() -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        small_alloc::live_bytes()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        0
    }
}

/// High-water mark of the slab allocator live bytes since isolate start.
#[unsafe(no_mangle)]
pub extern "C" fn rt_alloc_peak_bytes() -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        small_alloc::peak_bytes()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        0
    }
}

/// Builds and caches a clean prepared engine for build-time Wasm memory snapshotting.
#[unsafe(no_mangle)]
pub extern "C" fn rt_prepare_realm() -> i32 {
    WASM_PREPARED_ENGINE.with(|cell| {
        if cell.borrow().is_some() {
            return 1;
        }
        match WaveWindEngine::new_for_snapshot(1280.0, 720.0) {
            Ok(mut engine) => {
                let mut host = WaveWindHost::new(Rc::clone(&engine.state));
                let _guard = StateGuard::enter(&engine.state);
                let _ = engine.realm.vm.collect_garbage(&mut host);
                drop(_guard);
                *cell.borrow_mut() = Some(engine);
                1
            }
            Err(_) => 0,
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn rt_init(width: f32, height: f32) -> i32 {
    ensure_seed_source();
    // Drop the previous engine before constructing the new one so peak memory never holds
    // two engines simultaneously.
    WASM_ENGINE.with(|cell| *cell.borrow_mut() = None);
    WASM_PARSE_STREAM.with(|slot| *slot.borrow_mut() = None);
    WASM_LAST_RESULT.with(|r| *r.borrow_mut() = Vec::new());
    if let Some(mut engine) = WASM_PREPARED_ENGINE.with(|cell| cell.borrow_mut().take()) {
        // Rebuilds the prepared realm's atom table under the runtime instance seed.
        engine.realm.rekey();
        // Kick V8 Liftoff->TurboFan tier-up of `run_u32` now that bootstrap JS was skipped.
        engine.realm.vm.prime_interpreter();
        let mut s = engine.state.borrow_mut();
        let mut vp = s.page.doc.viewport();
        if vp.width != width || vp.height != height {
            vp.width = width;
            vp.height = height;
            s.page.doc.set_viewport(vp);
        }
        drop(s);
        WASM_ENGINE.with(|cell| *cell.borrow_mut() = Some(engine));
        return 0;
    }
    match WaveWindEngine::new(width, height) {
        Ok(engine) => {
            WASM_ENGINE.with(|cell| *cell.borrow_mut() = Some(engine));
            0
        }
        Err(_) => -1,
    }
}

/// # Safety
/// `url`, `ct` and `body` pointer/length pairs must be valid slices for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_preload(
    url_ptr: *const u8,
    url_len: usize,
    ct_ptr: *const u8,
    ct_len: usize,
    body_ptr: *const u8,
    body_len: usize,
    status: u16,
) -> i32 {
    let url =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(url_ptr, url_len)) };
    let ct = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ct_ptr, ct_len)) };
    let body = unsafe { std::slice::from_raw_parts(body_ptr, body_len) };
    WASM_ENGINE.with(|cell| {
        if let Some(engine) = cell.borrow_mut().as_mut() {
            // Skip the copy when the same URL is preloaded twice (page HTML is often passed both
            // directly and as a recorded resource).
            engine
                .state
                .borrow_mut()
                .preload_slice(url, status, ct, body);
            0
        } else {
            -1
        }
    })
}

/// Drops cached non-image/non-font preload bodies above the keep threshold after a page load.
fn release_large_preloads(state: &mut WaveWindState) {
    state.preloaded_resources.retain(|url, resp| {
        resp.body.len() <= PRELOAD_KEEP_BYTES
            || crate::resources::is_image_resource(url, &resp.content_type)
            || crate::resources::is_font_resource(url, &resp.content_type)
    });
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn store_page_metrics(m: &PageMetrics) -> usize {
    let error_list = m
        .errors
        .iter()
        .take(10)
        .map(|e| json_string(e))
        .collect::<Vec<_>>()
        .join(",");
    let json = format!(
        "{{\"title\":{},\"domNodes\":{},\"reflectorsLive\":{},\"reflectorsAllocated\":{},\"reflectorsSwept\":{},\"listenerNodes\":{},\"domOps\":{},\"selectorHits\":{},\"selectorMisses\":{},\"attrHits\":{},\"attrMisses\":{},\"layoutRuns\":{},\"paintRuns\":{},\"ksc0Bytes\":{},\"ksc0Ops\":{},\"windAllocs\":{},\"windGcs\":{},\"scripts\":{},\"errors\":{},\"errorList\":[{}]}}",
        json_string(&m.title),
        m.dom_nodes,
        m.reflectors_live,
        m.reflectors_allocated,
        m.reflectors_swept,
        m.listener_nodes,
        m.dom_ops,
        m.selector_cache_hits,
        m.selector_cache_misses,
        m.attr_cache_hits,
        m.attr_cache_misses,
        m.layout_runs,
        m.paint_runs,
        m.ksc0_bytes,
        m.ksc0_ops,
        m.wind_alloc_count,
        m.wind_gc_count,
        m.scripts_executed,
        m.errors.len(),
        error_list,
    );
    let bytes = json.into_bytes();
    let len = bytes.len();
    store_last_result(bytes);
    len
}

/// # Safety
/// `url` pointer/length must be a valid UTF-8 slice for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_parse_begin(url_ptr: *const u8, url_len: usize) -> i32 {
    let url =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(url_ptr, url_len)) };
    WASM_PARSE_STREAM.with(|slot| *slot.borrow_mut() = None);
    WASM_LAST_RESULT.with(|r| *r.borrow_mut() = Vec::new());
    WASM_ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(engine) = borrow.as_mut() else {
            return -1;
        };
        let pending = engine.begin_parse(url);
        WASM_PARSE_STREAM.with(|slot| *slot.borrow_mut() = Some(pending));
        0
    })
}

/// # Safety
/// `ptr` must point to `len` readable bytes for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_parse_chunk(ptr: *const u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    WASM_PARSE_STREAM.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(pending) = slot.as_mut() else {
            return -1;
        };
        scan_chunk_iframe(pending, bytes);
        pending.stream.feed(bytes);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn rt_parse_finish(run_scripts: u32, paint: u32) -> usize {
    WASM_LAST_RESULT.with(|r| *r.borrow_mut() = Vec::new());
    let pending = WASM_PARSE_STREAM.with(|slot| slot.borrow_mut().take());
    let Some(pending) = pending else {
        return 0;
    };
    let PendingParse {
        url,
        stream,
        has_iframe,
        ..
    } = pending;
    let doc = stream.finish();
    WASM_ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(engine) = borrow.as_mut() else {
            return 0;
        };
        {
            let mut s = engine.state.borrow_mut();
            s.page.install_parsed_document(doc, has_iframe);
        }
        let m = engine.finish_load_page(&url, &[], run_scripts != 0, paint != 0);
        store_page_metrics(&m)
    })
}

/// # Safety
/// `url` and `html` pointer/length pairs must be valid UTF-8 slices for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_load_page(
    url_ptr: *const u8,
    url_len: usize,
    html_ptr: *const u8,
    html_len: usize,
    run_scripts: u32,
    paint: u32,
) -> usize {
    let url =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(url_ptr, url_len)) };
    let html =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(html_ptr, html_len)) };
    WASM_LAST_RESULT.with(|r| *r.borrow_mut() = Vec::new());
    WASM_ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(engine) = borrow.as_mut() else {
            return 0;
        };
        let m = engine.load_page(url, html, &[], run_scripts != 0, paint != 0);
        store_page_metrics(&m)
    })
}

/// # Safety
/// `src_ptr` must point to `src_len` bytes of valid UTF-8 for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_eval(src_ptr: *const u8, src_len: usize) -> usize {
    let src =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(src_ptr, src_len)) };
    drop_large_last_result();
    WASM_ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(engine) = borrow.as_mut() else {
            return 0;
        };
        let out = engine.eval_js(src).unwrap_or_else(|e| format!("ERR: {e}"));
        let bytes = out.into_bytes();
        let len = bytes.len();
        store_last_result(bytes);
        len
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn rt_result_ptr() -> *const u8 {
    WASM_LAST_RESULT.with(|r| r.borrow().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn rt_render_ksc0() -> usize {
    drop_large_last_result();
    WASM_ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(engine) = borrow.as_mut() else {
            return 0;
        };
        let bytes = engine.render_ksc0();
        let len = bytes.len();
        store_last_result(bytes);
        len
    })
}

/// Hands back the scene stored by `cdp_record_scene` when called with `binary: true`.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn rt_take_last_scene() -> usize {
    drop_large_last_result();
    let bytes = LAST_RECORDED_SCENE.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let len = bytes.len();
    store_last_result(bytes);
    len
}

/// # Safety
/// `method` and `params` pointer/length pairs must be valid UTF-8 slices for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_cdp(
    method_ptr: *const u8,
    method_len: usize,
    params_ptr: *const u8,
    params_len: usize,
) -> usize {
    let method = unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(method_ptr, method_len))
    };
    let params = unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(params_ptr, params_len))
    };
    drop_large_last_result();
    WASM_ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(engine) = borrow.as_mut() else {
            return 0;
        };
        let bytes = cdp::dispatch_cdp(engine, method, params).into_bytes();
        let len = bytes.len();
        store_last_result(bytes);
        len
    })
}

/// Re-entry callback invoked by `worker.js` when a host WebAssembly module calls a JS import.
#[unsafe(no_mangle)]
pub extern "C" fn rt_wasm_invoke_cb(
    cb_id: u32,
    args_ptr: *const u8,
    args_len: u32,
    out_pair: *mut u32,
) -> u32 {
    web_apis::wasm_bridge::handle_wasm_invoke_cb(cb_id, args_ptr, args_len, out_pair)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_page_runs_script_layout_and_computed_style() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><head><title>init</title></head><body><p id="p" style="color: rgb(255, 0, 0)">hello</p><script>document.title = "ran";</script></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], true, true);
        assert_eq!(metrics.title, "ran");
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

        let rect = engine
            .eval_js(
                "(function(){var r=document.getElementById('p').getBoundingClientRect(); return r.width > 0 && r.height > 0 ? 'ok' : (r.width+','+r.height);})()",
            )
            .expect("rect");
        assert_eq!(rect, "ok");

        let color = engine
            .eval_js("getComputedStyle(document.getElementById('p')).color")
            .expect("computed color");
        assert_eq!(color, "rgb(255, 0, 0)");
    }

    #[test]
    fn gc_preserves_expando_and_listener_wrappers_and_sweeps_bare_ones() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><div id="keep"></div><div id="sweep"></div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

        let setup = engine
            .eval_js(
                r#"(function(){
                    var keep = document.getElementById('keep');
                    keep.__expando = 42;
                    keep.addEventListener('click', function(){ this.__fired = 7; });
                    var bare = document.createElement('div');
                    bare.id = 'bare';
                    document.body.appendChild(bare);
                    bare.nodeType;
                    var swept = document.getElementById('sweep');
                    swept.nodeType;
                    return 'ok';
                })()"#,
            )
            .expect("setup");
        assert_eq!(setup, "ok");

        engine.force_gc();
        let after = engine.snapshot_metrics(0);
        assert!(
            after.reflectors_swept > 0,
            "expected bare reflectors to be swept, got {}",
            after.reflectors_swept
        );

        let verify = engine
            .eval_js(
                r#"(function(){
                    var keep = document.getElementById('keep');
                    if (keep.__expando !== 42) return 'expando lost: ' + keep.__expando;
                    keep.dispatchEvent(new Event('click'));
                    if (keep.__fired !== 7) return 'listener lost: ' + keep.__fired;
                    return 'ok';
                })()"#,
            )
            .expect("verify");
        assert_eq!(verify, "ok");
    }

    #[test]
    fn css_style_declaration_supports_in_operator() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><div id="d"></div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

        let result = engine
            .eval_js(
                r#"(function(){
                    var s = document.createElement('div').style;
                    if (!('animation' in s)) return 'animation missing';
                    if (!('transition' in s)) return 'transition missing';
                    if (!('transform' in s)) return 'transform missing';
                    if (!('display' in s)) return 'display missing';
                    if (!('color' in s)) return 'color missing';
                    if (!('cssText' in s)) return 'cssText missing';
                    if (!('WebkitAnimation' in s)) return 'WebkitAnimation missing';
                    if (!('webkitAnimation' in s)) return 'webkitAnimation missing';
                    if ('MozAnimation' in s) return 'moz prefixed should be absent';
                    return 'ok';
                })()"#,
            )
            .expect("style in operator");
        assert_eq!(result, "ok");
    }

    #[test]
    fn svg_attribute_case_is_preserved() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html =
            r#"<!doctype html><html><body><svg id="s" viewBox="0 0 24 24"></svg></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

        let result = engine
            .eval_js(
                r#"(function(){
                    var svg = document.getElementById('s');
                    if (svg.getAttribute('viewBox') !== '0 0 24 24') return 'get parsed viewBox: ' + svg.getAttribute('viewBox');
                    if (!svg.hasAttribute('viewBox')) return 'hasAttribute viewBox false';
                    svg.setAttribute('viewBox', '0 0 10 10');
                    if (svg.getAttribute('viewBox') !== '0 0 10 10') return 'set viewBox: ' + svg.getAttribute('viewBox');
                    var names = svg.getAttributeNames();
                    if (names.indexOf('viewBox') < 0) return 'names: ' + names.join(',');
                    var created = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                    created.setAttribute('viewBox', '1 2 3 4');
                    if (created.getAttribute('viewBox') !== '1 2 3 4') return 'created viewBox: ' + created.getAttribute('viewBox');
                    if (created.getAttribute('viewbox') !== null) return 'created viewbox should be null';
                    svg.removeAttribute('viewBox');
                    if (svg.hasAttribute('viewBox')) return 'remove viewBox failed';
                    return 'ok';
                })()"#,
            )
            .expect("svg attrs");
        assert_eq!(result, "ok");
    }

    #[test]
    fn dom_parser_svg_returns_detached_svg_document_element() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><div id="app">app</div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

        let result = engine
            .eval_js(
                r#"(function(){
                    var parsed = new DOMParser().parseFromString(
                        '<svg id="__SVG_SPRITE_NODE__"><symbol id="icon-1"><path d="M0 0"/></symbol></svg>',
                        'image/svg+xml'
                    );
                    var root = parsed.documentElement;
                    if (!root) return 'no documentElement';
                    if (root.localName !== 'svg') return 'root: ' + root.localName;
                    if (root.getAttribute('id') !== '__SVG_SPRITE_NODE__') return 'id: ' + root.getAttribute('id');
                    var symbol = root.querySelector('symbol');
                    if (!symbol || symbol.getAttribute('id') !== 'icon-1') return 'symbol missing';
                    if (!symbol.querySelector('path')) return 'path missing';
                    var imported = document.importNode(root, true);
                    if (imported.localName !== 'svg' || imported.getAttribute('id') !== '__SVG_SPRITE_NODE__') return 'import failed';
                    document.body.appendChild(imported);
                    if (document.querySelectorAll('body > html').length !== 0) return 'html nested in body';
                    if (document.querySelectorAll('body > svg#__SVG_SPRITE_NODE__').length !== 1) return 'sprite not in body';
                    return 'ok';
                })()"#,
            )
            .expect("dom parser");
        assert_eq!(result, "ok");
    }

    #[test]
    fn repeated_geometry_reads_do_not_rerun_layout() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><p id="p">hello</p></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, true);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let before = metrics.layout_runs;

        let result = engine
            .eval_js(
                r#"(function(){
                    var p = document.getElementById('p');
                    for (var i = 0; i < 20; i++) p.getBoundingClientRect();
                    p.textContent = 'changed';
                    for (var i = 0; i < 20; i++) p.getBoundingClientRect();
                    return 'ok';
                })()"#,
            )
            .expect("geometry");
        assert_eq!(result, "ok");
        let after = engine.snapshot_metrics(0).layout_runs;
        assert_eq!(
            after,
            before + 1,
            "expected one layout for one mutation, got {} before and {} after",
            before,
            after
        );
    }

    #[test]
    fn css_custom_property_roundtrip() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><div id="d" style="--bg-opacity:.2"></div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var d = document.getElementById('d');
                    if (d.getAttribute('style') !== '--bg-opacity:.2') return 'parsed style=' + d.getAttribute('style');
                    if (d.style.getPropertyValue('--bg-opacity') !== '.2') return 'get=' + d.style.getPropertyValue('--bg-opacity');
                    d.style.setProperty('--bg-opacity', '.5');
                    if (d.style.getPropertyValue('--bg-opacity') !== '.5') return 'after set=' + d.style.getPropertyValue('--bg-opacity') + ' attr=' + d.getAttribute('style');
                    return 'ok';
                })()"#,
            )
            .expect("custom prop");
        assert_eq!(result, "ok");
    }

    #[test]
    fn transition_computed_value() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><head><style>.x{transition:all .5s}</style></head><body><div id="d" class="x"></div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var cs = getComputedStyle(document.getElementById('d'));
                    window.__done = false;
                    window.__raf = 0;
                    window.__t = false;
                    setTimeout(function(){ window.__t = true; }, 10);
                    requestAnimationFrame(function(){ window.__raf = 1; requestAnimationFrame(function(){ window.__raf = 2; setTimeout(function(){ window.__done = true; }, 501); }); });
                    return 'dur=' + cs.transitionDuration + ' delay=' + cs.transitionDelay + ' prop=' + cs.transitionProperty + ' done=' + window.__done + ' raf=' + window.__raf + ' t=' + window.__t;
                })()"#,
            )
            .expect("computed transition");
        let after = engine
            .eval_js("window.__t + ',' + window.__raf + ',' + window.__done")
            .expect("after");
        assert!(result.starts_with("dur=0.5s delay=0s prop=all"), "{result}");
        assert_eq!(after, "true,2,true");
    }

    #[test]
    fn jquery_clone_checked_support() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><p>x</p></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var fragment=document.createDocumentFragment();
                    var div=fragment.appendChild(document.createElement("div"));
                    var input=document.createElement("input");
                    input.setAttribute("type","radio");
                    input.setAttribute("checked","checked");
                    input.setAttribute("name","t");
                    div.appendChild(input);
                    var c1=div.cloneNode(true).cloneNode(true);
                    if (!c1.lastChild) return 'first clone lastChild null';
                    div.innerHTML="<textarea>x</textarea>";
                    var clone=div.cloneNode(true);
                    if (!clone.lastChild) return 'clone lastChild null';
                    if (clone.lastChild.defaultValue !== 'x') return 'defaultValue=' + clone.lastChild.defaultValue;
                    return 'ok';
                })()"#,
            )
            .expect("clone");
        assert_eq!(result, "ok");
    }

    #[test]
    fn dynamic_chunks_doc_write_and_timer_cap() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        engine.preload_resource(
            "https://example.test/chunk.css",
            200,
            "text/css",
            b"body { color: red; }".to_vec(),
        );
        engine.preload_resource(
            "https://example.test/chunk.js",
            200,
            "text/javascript",
            b"window.__chunkLoaded = true;".to_vec(),
        );
        let html = r#"<!doctype html><html><head></head><body>
<script>
window.__cssLoaded = false;
var link = document.createElement('link');
link.rel = 'stylesheet';
link.href = '/chunk.css';
link.onload = function(){ window.__cssLoaded = true; };
document.head.appendChild(link);
var s = document.createElement('script');
s.src = '/chunk.js';
document.head.appendChild(s);
window.__longFired = false;
setTimeout(function(){ window.__longFired = true; }, 120000);
window.__shortFired = false;
setTimeout(function(){ window.__shortFired = true; }, 10);
</script>
</body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], true, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

        let result = engine
            .eval_js(
                r#"(function(){
                    if (!window.__cssLoaded) return 'link load missing';
                    if (!window.__chunkLoaded) return 'chunk script missing';
                    if (!window.__shortFired) return 'short timer missing';
                    if (window.__longFired) return 'long timer fired';
                    return 'ok';
                })()"#,
            )
            .expect("chunk check");
        assert_eq!(result, "ok");

        let written = engine
            .eval_js(
                r#"(function(){
                    document.write('<!doctype html><html><head><title>x</title></head><body><div id="written">w</div></body></html>');
                    var writtenHtml = document.body.innerHTML;
                    if (writtenHtml.indexOf('<html') >= 0) return 'write html nested: ' + writtenHtml;
                    if (writtenHtml.indexOf('<head') >= 0) return 'write head nested: ' + writtenHtml;
                    if (!document.getElementById('written')) return 'written missing: ' + writtenHtml;
                    document.body.innerHTML = '<html><head><title>y</title></head><body><span id="inner">i</span></body></html>';
                    var html = document.body.innerHTML;
                    if (html.indexOf('<html') >= 0) return 'html nested: ' + html;
                    if (html.indexOf('<head') >= 0) return 'head nested: ' + html;
                    if (!document.getElementById('inner')) return 'inner missing: ' + html;
                    return 'ok';
                })()"#,
            )
            .expect("doc write");
        assert_eq!(written, "ok");
    }

    #[test]
    fn nomodule_scripts_are_skipped() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        engine.preload_resource(
            "https://example.test/nomodule.js",
            200,
            "text/javascript",
            b"window.__externalNomodule = true;".to_vec(),
        );
        engine.preload_resource(
            "https://example.test/normal.js",
            200,
            "text/javascript",
            b"window.__externalNormal = true;".to_vec(),
        );
        let html = r#"<!doctype html><html><body>
<script nomodule>window.__inlineNomodule = true;</script>
<script>window.__inlineNormal = true;</script>
<script nomodule src="/nomodule.js"></script>
<script src="/normal.js"></script>
<script type="module" nomodule>window.__moduleNomodule = true;</script>
<script>
  var s = document.createElement('script');
  s.setAttribute('nomodule', '');
  s.textContent = 'window.__dynamicNomodule = true;';
  document.body.appendChild(s);
</script>
</body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], true, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    return [
                      window.__inlineNomodule,
                      window.__inlineNormal,
                      window.__externalNomodule,
                      window.__externalNormal,
                      window.__moduleNomodule,
                      window.__dynamicNomodule
                    ].map(function(v){ return v === undefined ? 'u' : String(v); }).join(',');
                })()"#,
            )
            .expect("nomodule check");
        assert_eq!(result, "u,true,u,true,u,u");
    }

    #[test]
    fn prepared_realm_fast_path_updates_viewport_and_falls_back_on_reinit() {
        assert_eq!(rt_prepare_realm(), 1);
        assert_eq!(rt_prepare_realm(), 1);
        assert_eq!(rt_init(800.0, 600.0), 0);
        WASM_ENGINE.with(|cell| {
            let guard = cell.borrow();
            let eng = guard.as_ref().expect("engine initialized");
            let vp = eng.state.borrow().page.doc.viewport();
            assert_eq!((vp.width, vp.height), (800.0, 600.0));
        });
        assert_eq!(rt_init(640.0, 480.0), 0);
        WASM_ENGINE.with(|cell| {
            let guard = cell.borrow();
            let eng = guard.as_ref().expect("engine re-initialized");
            let vp = eng.state.borrow().page.doc.viewport();
            assert_eq!((vp.width, vp.height), (640.0, 480.0));
        });
    }

    #[test]
    fn webgl_contexts_are_unavailable() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><canvas id="c"></canvas></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var c = document.getElementById('c');
                    return String(c.getContext('webgl')) + ',' + String(c.getContext('webgl2'));
                })()"#,
            )
            .expect("getContext");
        assert_eq!(result, "null,null");
    }

    #[test]
    fn private_event_and_headers_names_are_inert() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><div id="p"><div id="c"></div></div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var hit = [];
                    var p = document.getElementById('p');
                    var c = document.getElementById('c');
                    c.addEventListener('x', function(){ hit.push('c'); });
                    p.addEventListener('x', function(){ hit.push('p'); });
                    var e = new Event('x', {bubbles:true});
                    e.__ks_stopPropagation = true;
                    e.__ks_stopImmediatePropagation = true;
                    c.dispatchEvent(e);
                    var r = new Response('ok', {headers:{'x-a':'1'}});
                    delete r.headers.__ks_response_guard;
                    r.headers.set('set-cookie', 'x=1');
                    return hit.join(',') + '|' + String(r.headers.get('set-cookie'));
                })()"#,
            )
            .expect("inert names");
        assert_eq!(result, "c,p|null");
    }

    #[test]
    fn private_registry_globals_and_prototype_pollution_are_inert() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var before = [typeof window.__ks_webapis, typeof window.__ks_cssom_registry, typeof window.__ks_cdp_objs].join(',');
                    window.__ks_webapis = {bogus:true};
                    window.__ks_cssom_registry = {bogus:true};
                    window.__ks_cdp_objs = {bogus:true};
                    Object.prototype.__ks_detached_document = 1;
                    var el = document.createElement('div');
                    el.style.color = 'red';
                    var ok = el.ownerDocument === document && el.style.color === 'red';
                    delete Object.prototype.__ks_detached_document;
                    return before + '|' + ok;
                })()"#,
            )
            .expect("inert globals");
        assert_eq!(result, "undefined,undefined,undefined|true");
    }

    #[test]
    fn private_slots_are_hidden_from_enumeration_and_proxies() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><div id="e"></div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var bad = [];
                    function check(label, o) {
                        function scan(keys) {
                            for (var i = 0; i < keys.length; i++) {
                                var n = typeof keys[i] === 'string' ? keys[i] : String(keys[i]);
                                if (n.indexOf('__ks') === 0 || n.indexOf('__rt') === 0) bad.push(label + ':' + n);
                            }
                        }
                        scan(Object.keys(o));
                        scan(Object.getOwnPropertyNames(o));
                        scan(Object.getOwnPropertySymbols(o));
                        scan(Reflect.ownKeys(o));
                        for (var k in o) scan([k]);
                        try { var j = JSON.parse(JSON.stringify(o)); } catch (e) {}
                        try { var a = Object.assign({}, o); scan(Object.keys(a)); } catch (e) {}
                        try { var s = Object.assign({}, {...o}); scan(Object.keys(s)); } catch (e) {}
                        try {
                            var c = structuredClone(o);
                            if (c && typeof c === 'object') {
                                scan(Object.keys(c));
                                scan(Object.getOwnPropertyNames(c));
                                scan(Reflect.ownKeys(c));
                            }
                        } catch (e) {}
                        var traps = {
                            get: function(t, k) { return t[k]; },
                            set: function(t, k, v) { t[k] = v; return true; },
                            has: function(t, k) { return k in t; },
                            ownKeys: function(t) { return Reflect.ownKeys(t); },
                            getOwnPropertyDescriptor: function(t, k) { return Reflect.getOwnPropertyDescriptor(t, k); },
                            defineProperty: function(t, k, d) { return Reflect.defineProperty(t, k, d); },
                            deleteProperty: function(t, k) { return Reflect.deleteProperty(t, k); },
                            getPrototypeOf: function(t) { return Reflect.getPrototypeOf(t); },
                            isExtensible: function(t) { return Reflect.isExtensible(t); },
                            preventExtensions: function(t) { return Reflect.preventExtensions(t); }
                        };
                        try {
                            var p = new Proxy(o, traps);
                            scan(Reflect.ownKeys(p));
                            scan(Object.getOwnPropertyNames(p));
                            scan(Object.keys(p));
                        } catch (e) {}
                    }
                    var el = document.getElementById('e');
                    var ev = new Event('x');
                    var req = new Request('https://example.test/');
                    var headers = new Headers({'x-a':'1'});
                    var stream = new ReadableStream({start: function(c){ c.enqueue('a'); c.close(); }});
                    var fd = new FormData(); fd.append('a', 'b');
                    check('window', window);
                    check('document', document);
                    check('element', el);
                    check('event', ev);
                    check('request', req);
                    check('headers', headers);
                    check('stream', stream);
                    check('formdata', fd);
                    return bad.length ? bad.join(',') : 'ok';
                })()"#,
            )
            .expect("hidden slots");
        assert_eq!(result, "ok");
    }

    #[test]
    fn private_slots_survive_frozen_objects() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var h = new Headers({'x-a':'1'});
                    Object.freeze(h);
                    h.set('x-b', '2');
                    var fd = new FormData();
                    Object.freeze(fd);
                    fd.append('k', 'v');
                    var e = new Event('z');
                    Object.freeze(e);
                    var hits = 0;
                    var t = document.createElement('div');
                    t.addEventListener('z', function(){ hits++; });
                    t.dispatchEvent(e);
                    return h.get('x-a') + ',' + h.get('x-b') + ',' + fd.get('k') + ',' + hits;
                })()"#,
            )
            .expect("frozen objects");
        assert_eq!(result, "1,2,v,1");
    }

    #[test]
    fn window_reachable_objects_have_no_private_own_names() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><div id="d"></div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var seen = new Set();
                    var queue = [[window, 'window']];
                    function seed(label, value) {
                        if (value !== null && (typeof value === 'object' || typeof value === 'function')) {
                            queue.push([value, label]);
                        }
                    }
                    seed('document', document);
                    seed('element', document.getElementById('d'));
                    seed('request', new Request('https://example.test/'));
                    seed('response', new Response('ok'));
                    seed('headers', new Headers({'x-a':'1'}));
                    seed('blob', new Blob(['x']));
                    seed('stream', new ReadableStream({start: function(c){ c.close(); }}));
                    seed('range', document.createRange());
                    seed('selection', document.getSelection());
                    seed('event', new Event('x'));
                    seed('port', new MessageChannel().port1);
                    seed('observer', new MutationObserver(function(){}));
                    var frame = document.createElement('iframe');
                    document.body.appendChild(frame);
                    seed('iframe-window', frame.contentWindow);
                    var bad = [];
                    var count = 0;
                    while (queue.length && count < 20000) {
                        var item = queue.shift();
                        var o = item[0], path = item[1];
                        if (o === null || (typeof o !== 'object' && typeof o !== 'function')) continue;
                        if (seen.has(o)) continue;
                        seen.add(o);
                        count++;
                        var keys = [];
                        try { keys = Reflect.ownKeys(o); } catch (e) { keys = []; }
                        for (var i = 0; i < keys.length; i++) {
                            var k = keys[i];
                            var n = typeof k === 'string' ? k : String(k);
                            if (n.indexOf('__ks') === 0 || n.indexOf('__rt') === 0) {
                                bad.push(path + '.' + n);
                                break;
                            }
                            var d;
                            try { d = Object.getOwnPropertyDescriptor(o, k); } catch (e) { continue; }
                            if (!d) continue;
                            if ('value' in d && d.value && (typeof d.value === 'object' || typeof d.value === 'function')) {
                                queue.push([d.value, path + '.' + n]);
                            }
                            if (typeof d.get === 'function') queue.push([d.get, path + '.get:' + n]);
                            if (typeof d.set === 'function') queue.push([d.set, path + '.set:' + n]);
                        }
                        var proto;
                        try { proto = Object.getPrototypeOf(o); } catch (e) { proto = null; }
                        if (proto) queue.push([proto, path + '.__proto__']);
                    }
                    return bad.length ? bad.join(',') : 'ok:' + count;
                })()"#,
            )
            .expect("walk");
        assert!(
            result.starts_with("ok:"),
            "private own names reachable from window: {result}"
        );
    }

    #[test]
    fn attack_replaced_weakset_has_does_not_disable_no_cors_guard() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var origHas = WeakSet.prototype.has, origAdd = WeakSet.prototype.add;
                    WeakSet.prototype.has = function(){ return false; };
                    WeakSet.prototype.add = function(){ return this; };
                    var r = new Request('https://example.test/', {mode:'no-cors'});
                    r.headers.set('x-evil', '1');
                    r.headers.set('accept', 'text/plain');
                    var out = String(r.headers.get('x-evil')) + '|' + String(r.headers.get('accept'));
                    WeakSet.prototype.has = origHas; WeakSet.prototype.add = origAdd;
                    return out;
                })()"#,
            )
            .expect("weakset attack");
        assert_eq!(result, "null|text/plain");
    }

    #[test]
    fn attack_replaced_weakmap_methods_do_not_leak_stream_state() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let started = engine
            .eval_js(
                r#"(function(){
                    window.__wmStolen = [];
                    WeakMap.prototype.set = function(k, v){ window.__wmStolen.push([this, k, v]); return this; };
                    WeakMap.prototype.get = function(k){ window.__wmStolen.push([this, k]); return undefined; };
                    WeakMap.prototype.has = function(k){ window.__wmStolen.push([this, k]); return false; };
                    var s = new ReadableStream({start: function(c){ c.enqueue('hi'); c.close(); }});
                    var reader = s.getReader();
                    window.__wmResult = 'pending';
                    reader.read().then(function(r){ window.__wmResult = r.value + '|' + r.done; }, function(e){ window.__wmResult = 'err:' + e; });
                    return 'ok';
                })()"#,
            )
            .expect("weakmap attack");
        assert_eq!(started, "ok");
        let result = engine
            .eval_js("String(window.__wmResult) + '|' + String(window.__wmStolen.length)")
            .expect("weakmap result");
        assert_eq!(result, "hi|false|0");
    }

    #[test]
    fn attack_object_prototype_hook_accessor_is_not_used() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body><div id="d"></div></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    window.__hookStolen = 'none';
                    window.__hookRead = 'none';
                    Object.defineProperty(Object.prototype, "hasIntersectionObservers", {
                        configurable: true,
                        get: function(){ window.__hookRead = 'get'; return true; },
                        set: function(v){ window.__hookStolen = 'set'; }
                    });
                    var o = new IntersectionObserver(function(){});
                    o.observe(document.getElementById('d'));
                    setTimeout(function(){}, 0);
                    return 'ok';
                })()"#,
            )
            .expect("hook attack");
        assert_eq!(result, "ok");
        let result = engine
            .eval_js("String(window.__hookStolen) + '|' + String(window.__hookRead)")
            .expect("hook result");
        assert_eq!(result, "none|none");
    }

    #[test]
    fn attack_replaced_promise_then_does_not_expose_fetch_internals() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        engine.state.borrow_mut().async_fetch_enabled = true;
        let started = engine
            .eval_js(
                r#"(function(){
                    window.__thenCalled = 0;
                    Promise.prototype.then = function(){ window.__thenCalled++; return this; };
                    window.__fetchPromise = fetch('https://example.test/api/data');
                    return 'ok';
                })()"#,
            )
            .expect("then attack");
        assert_eq!(started, "ok");
        let result = engine
            .eval_js("String(window.__thenCalled)")
            .expect("then result");
        assert_eq!(result, "0");
    }

    #[test]
    fn control_untouched_builtins_keep_features_working() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = r#"<!doctype html><html><body></body></html>"#;
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let started = engine
            .eval_js(
                r#"(function(){
                    var r = new Request('https://example.test/', {mode:'no-cors'});
                    r.headers.set('accept', 'text/plain');
                    r.headers.set('x-evil', '1');
                    var s = new ReadableStream({start: function(c){ c.enqueue('hi'); c.close(); }});
                    var reader = s.getReader();
                    window.__control = 'pending';
                    reader.read().then(function(x){
                        window.__control = String(r.headers.get('accept')) + '|' + String(r.headers.get('x-evil')) + '|' + x.value + ',' + x.done;
                    });
                    return 'ok';
                })()"#,
            )
            .expect("control");
        assert_eq!(started, "ok");
        let result = engine.eval_js("String(window.__control)").expect("control result");
        assert_eq!(result, "text/plain|null|hi,false");
    }
}
