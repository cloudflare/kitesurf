// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared runtime state for the Drop-V8 Wind + Wave engine:
//! - Dense reflector table (0 B untouched, 32 B Class0 touched) and prototype registry
//! - Dynamic host objects (`CSSStyleDeclaration`, `DOMTokenList`, `URL`, observers, etc.)
//! - `WaveWindHost` implementing Wind's `HostHooks<Vm>` with GC wrapper preservation!

use std::cell::RefCell;
use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};
use url::Url;
use wave_dom::{NodeId, NodeKind};
use wind::atom::Atom;
use wind::error::{ErrorKind, JsError};
use wind::heap::{ElementsKind, ObjHeader, ObjectKind, SlabClass};
use wind::host::{HostHooks, PropDesc};
use wind::HostHandle;
use wind::value::{ObjectId, ShapeId, Value};
use wind::vm::{NativeFnPtr, Vm};

use crate::events::EventRegistry;
use crate::strings::{StringBridge, intern_js_str};
use crate::traits::{WaveDocument, WaveNode, WavePage};

thread_local! {
    static ACTIVE_STATE: RefCell<Option<Rc<RefCell<WaveWindState>>>> = const { RefCell::new(None) };
}

/// RAII guard binding `state` as the active thread-local host state during Wind execution.
pub struct StateGuard {
    prev: Option<Rc<RefCell<WaveWindState>>>,
}

impl StateGuard {
    pub fn enter(state: &Rc<RefCell<WaveWindState>>) -> Self {
        let prev = ACTIVE_STATE.with(|cell| cell.borrow_mut().replace(Rc::clone(state)));
        Self { prev }
    }
}

impl Drop for StateGuard {
    fn drop(&mut self) {
        ACTIVE_STATE.with(|cell| {
            *cell.borrow_mut() = self.prev.take();
        });
    }
}

/// Runs `f` with an immutable borrow of the active `WaveWindState`.
/// Never call back into `vm.call_value` inside `f`!
#[inline]
pub fn with_state<R>(f: impl FnOnce(&WaveWindState) -> R) -> R {
    ACTIVE_STATE.with(|cell| {
        let rc = cell
            .borrow()
            .as_ref()
            .expect("WaveWindState not active")
            .clone();
        let borrow = rc.borrow();
        f(&borrow)
    })
}

/// Runs `f` with a mutable borrow of the active `WaveWindState`.
/// Never call back into `vm.call_value` inside `f`!
#[inline]
pub fn with_state_mut<R>(f: impl FnOnce(&mut WaveWindState) -> R) -> R {
    ACTIVE_STATE.with(|cell| {
        let rc = cell
            .borrow()
            .as_ref()
            .expect("WaveWindState not active")
            .clone();
        let mut borrow = rc.borrow_mut();
        f(&mut borrow)
    })
}

/// Cached prototype `ObjectId`s for the entire DOM + Web API hierarchy.
#[derive(Default, Clone)]
pub struct Protos {
    pub event_target: Option<ObjectId>,
    pub node: Option<ObjectId>,
    pub character_data: Option<ObjectId>,
    pub text: Option<ObjectId>,
    pub comment: Option<ObjectId>,
    pub document_type: Option<ObjectId>,
    pub document: Option<ObjectId>,
    pub document_fragment: Option<ObjectId>,
    pub shadow_root: Option<ObjectId>,
    pub element: Option<ObjectId>,
    pub html_element: Option<ObjectId>,
    pub svg_element: Option<ObjectId>,
    // HTML element subclasses
    pub html_input: Option<ObjectId>,
    pub html_textarea: Option<ObjectId>,
    pub html_select: Option<ObjectId>,
    pub html_option: Option<ObjectId>,
    pub html_button: Option<ObjectId>,
    pub html_form: Option<ObjectId>,
    pub html_anchor: Option<ObjectId>,
    pub html_link: Option<ObjectId>,
    pub html_script: Option<ObjectId>,
    pub html_style: Option<ObjectId>,
    pub html_image: Option<ObjectId>,
    pub html_iframe: Option<ObjectId>,
    pub html_template: Option<ObjectId>,
    pub html_label: Option<ObjectId>,
    pub html_meta: Option<ObjectId>,
    pub html_canvas: Option<ObjectId>,
    pub html_media: Option<ObjectId>,
    pub html_dialog: Option<ObjectId>,
    pub html_details: Option<ObjectId>,
    pub html_div: Option<ObjectId>,
    pub html_span: Option<ObjectId>,
    pub html_unknown: Option<ObjectId>,
    // Supporting DOM/CSSOM/Observer/WebAPI prototypes
    pub node_list: Option<ObjectId>,
    pub html_collection: Option<ObjectId>,
    pub dom_token_list: Option<ObjectId>,
    pub css_style_declaration: Option<ObjectId>,
    pub css_style_sheet: Option<ObjectId>,
    pub dom_rect: Option<ObjectId>,
    pub event: Option<ObjectId>,
    pub custom_event: Option<ObjectId>,
    pub ui_event: Option<ObjectId>,
    pub mouse_event: Option<ObjectId>,
    pub keyboard_event: Option<ObjectId>,
    pub focus_event: Option<ObjectId>,
    pub input_event: Option<ObjectId>,
    pub pointer_event: Option<ObjectId>,
    pub mutation_observer: Option<ObjectId>,
    pub resize_observer: Option<ObjectId>,
    pub intersection_observer: Option<ObjectId>,
    pub intersection_observer_entry: Option<ObjectId>,
    pub url: Option<ObjectId>,
    pub url_search_params: Option<ObjectId>,
    pub range: Option<ObjectId>,
    pub selection: Option<ObjectId>,
    pub tree_walker: Option<ObjectId>,
    pub storage: Option<ObjectId>,
    pub media_query_list: Option<ObjectId>,
    pub headers: Option<ObjectId>,
    pub response: Option<ObjectId>,
    pub request: Option<ObjectId>,
    pub abort_signal: Option<ObjectId>,
    pub abort_controller: Option<ObjectId>,
    pub dom_exception: Option<ObjectId>,
    pub message_port: Option<ObjectId>,
    pub xhr: Option<ObjectId>,
    pub worker: Option<ObjectId>,
    /// Tag-specific prototype lookup table (`local_name -> ObjectId`).
    pub tag_protos: FxHashMap<String, ObjectId>,
}

impl Protos {
    pub fn visit_roots(&self, visit: &mut dyn FnMut(Value)) {
        let all = [
            self.event_target,
            self.node,
            self.character_data,
            self.text,
            self.comment,
            self.document_type,
            self.document,
            self.document_fragment,
            self.shadow_root,
            self.element,
            self.html_element,
            self.svg_element,
            self.html_input,
            self.html_textarea,
            self.html_select,
            self.html_option,
            self.html_button,
            self.html_form,
            self.html_anchor,
            self.html_link,
            self.html_script,
            self.html_style,
            self.html_image,
            self.html_iframe,
            self.html_template,
            self.html_label,
            self.html_meta,
            self.html_canvas,
            self.html_media,
            self.html_dialog,
            self.html_details,
            self.html_div,
            self.html_span,
            self.html_unknown,
            self.node_list,
            self.html_collection,
            self.dom_token_list,
            self.css_style_declaration,
            self.css_style_sheet,
            self.dom_rect,
            self.event,
            self.custom_event,
            self.ui_event,
            self.mouse_event,
            self.keyboard_event,
            self.focus_event,
            self.input_event,
            self.pointer_event,
            self.mutation_observer,
            self.resize_observer,
            self.intersection_observer,
            self.intersection_observer_entry,
            self.url,
            self.url_search_params,
            self.range,
            self.selection,
            self.tree_walker,
            self.storage,
            self.media_query_list,
            self.headers,
            self.response,
            self.request,
            self.abort_signal,
            self.abort_controller,
            self.dom_exception,
            self.message_port,
            self.xhr,
            self.worker,
        ];
        for id in all.into_iter().flatten() {
            visit(Value::from_object(id));
        }
        for &id in self.tag_protos.values() {
            visit(Value::from_object(id));
        }
    }

    pub fn proto_for_node(&self, page: &WavePage, node: NodeId) -> Option<ObjectId> {
        if page.is_fragment(node) {
            return self.document_fragment;
        }
        match page.doc.links(node).map(|l| l.kind) {
            Some(NodeKind::Document) => self.document,
            Some(NodeKind::Text) => self.text,
            Some(NodeKind::Comment) => self.comment,
            Some(NodeKind::DocumentType) => self.document_type,
            Some(NodeKind::ShadowRoot) => self.shadow_root.or(self.document_fragment),
            Some(NodeKind::Element) => {
                if let Some(el) = page.doc.element(node) {
                    if el.ns().is_svg() {
                        return self.svg_element.or(self.element);
                    }
                    if !el.ns().is_html() {
                        return self.element;
                    }
                    let tag: &str = page.doc.tag_name(el).as_ref();
                    if let Some(&p) = self.tag_protos.get(tag) {
                        return Some(p);
                    }
                    if tag.contains('-') {
                        return self.html_element.or(self.element);
                    }
                    return self.html_unknown.or(self.html_element).or(self.element);
                }
                self.html_element.or(self.element)
            }
            _ => self.node,
        }
    }
}

/// Dense reflector table mapping `NodeId::index()` -> Wind `ObjectId` (`ObjectKind::DomNode`).
/// Untouched Wave nodes pay 0 bytes; touched nodes pay 32 B (`SlabClass::Class0`) + 4 B slot.
#[derive(Default)]
pub struct ReflectorTable {
    /// Dense slot table indexed by `NodeId::index()`, storing the node generation so a
    /// reused arena slot never hands JS a stale reflector.
    slots: Vec<Option<(NodeId, ObjectId)>>,
    /// Number of currently live reflectors.
    pub live_count: usize,
    /// Total reflectors ever allocated (telemetry).
    pub total_allocated: u64,
    /// Total reflectors reclaimed by GC (telemetry).
    pub total_swept: u64,
}

impl ReflectorTable {
    pub fn clear(&mut self) {
        self.slots = Vec::new();
        self.live_count = 0;
    }

    #[inline]
    pub fn get(&self, node: NodeId) -> Option<ObjectId> {
        match self.slots.get(node.index() as usize) {
            Some(Some((stored, obj))) if *stored == node => Some(*obj),
            _ => None,
        }
    }

    #[inline]
    pub fn insert(&mut self, node: NodeId, obj: ObjectId) {
        let idx = node.index() as usize;
        if idx >= self.slots.len() {
            self.slots.resize(idx + 1, None);
        }
        if self.slots[idx].is_none() {
            self.live_count += 1;
        }
        self.slots[idx] = Some((node, obj));
        self.total_allocated += 1;
    }

    #[inline]
    pub fn on_swept(&mut self, payload: u64) {
        if let Some(node) = NodeId::from_raw(payload as u32) {
            let idx = node.index() as usize;
            if let Some(slot) = self.slots.get_mut(idx)
                && let Some((stored, _)) = *slot
                && stored == node
            {
                *slot = None;
                self.live_count = self.live_count.saturating_sub(1);
                self.total_swept += 1;
            }
        }
    }

    /// Preserves the document root and connected nodes with JS expandos or listeners. Detached
    /// nodes keep their wrapper only while JS references it, so removed subtrees and framework
    /// expandos can be collected.
    pub fn visit_preserved_roots(
        &self,
        vm: &Vm,
        page: &WavePage,
        events: &EventRegistry,
        visit: &mut dyn FnMut(Value),
    ) {
        let doc_root = page.document_root();
        let any_listeners = events.has_any_listeners();
        for slot in &self.slots {
            let Some((_, obj)) = *slot else {
                continue;
            };
            let Some(payload) = vm.dom_node_payload(obj) else {
                continue;
            };
            let Some(nid) = NodeId::from_raw(payload as u32) else {
                continue;
            };
            if nid != doc_root && !page.is_connected(nid) && !page.is_fragment(nid) {
                continue;
            }
            let keep = nid == doc_root
                || vm.heap.dom_node_has_expandos(obj)
                || (any_listeners && events.has_node_listeners(nid));
            if keep {
                visit(Value::from_object(obj));
            }
        }
    }
}

/// Kinds of non-Node dynamic host objects managed by `WaveWindHost`.
#[derive(Clone, Debug)]
pub enum HostObjData {
    /// `element.style` (inline) or `getComputedStyle(el)` (readonly computed).
    CssStyleDecl { node: NodeId, computed: bool },
    /// `element.classList` or `element.relList`.
    TokenList { node: NodeId, attr: &'static str },
    /// `element.dataset` (`data-*` attribute proxy).
    Dataset { node: NodeId },
    /// `document.styleSheets[i]` or `style.sheet`.
    StyleSheet {
        owner: Option<NodeId>,
        href: Option<String>,
        disabled: bool,
        rules: Vec<String>,
    },
    /// `localStorage` (`is_session = false`) or `sessionStorage` (`true`).
    Storage { is_session: bool },
    /// `URL` instance backed by `url::Url`.
    UrlObj { url: Url },
    /// `URLSearchParams` instance (optionally linked to a `UrlObj` handle).
    UrlSearchParams {
        pairs: Vec<(String, String)>,
        owner_url: Option<HostHandle>,
    },
    /// `MutationObserver` instance.
    MutationObserver { id: u32 },
    /// `ResizeObserver` instance.
    ResizeObserver { id: u32 },
    /// `IntersectionObserver` instance.
    IntersectionObserver { id: u32 },
    /// `Range` instance.
    Range {
        start_container: NodeId,
        start_offset: u32,
        end_container: NodeId,
        end_offset: u32,
    },
    /// `TreeWalker` / `NodeIterator` instance.
    TreeWalker {
        root: NodeId,
        current: NodeId,
        what_to_show: u32,
        filter: Value,
    },
    /// `MediaQueryList` instance.
    MediaQueryList { media: String, matches: bool },
    /// `Headers` instance.
    Headers { entries: Vec<(String, String)> },
    /// `Response` instance.
    Response {
        url: String,
        status: u16,
        status_text: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// `XMLHttpRequest` instance.
    Xhr {
        method: String,
        url: String,
        ready_state: u16,
        status: u16,
        status_text: String,
        response_text: String,
        headers: Vec<(String, String)>,
        req_headers: Vec<(String, String)>,
    },
    /// `MessagePort` instance.
    MessagePort {
        peer: Option<HostHandle>,
        started: bool,
    },
}

/// Arena of non-Node host objects indexed by `HostHandle`.
#[derive(Default)]
pub struct HostObjArena {
    entries: Vec<Option<HostObjData>>,
    /// Freed slots reused by `alloc` so repeated wrapper churn never grows `entries` forever.
    free: Vec<u32>,
    /// Cached `element.style` reflector per `NodeId` raw value so `el.style === el.style`.
    pub style_cache: FxHashMap<u32, ObjectId>,
    /// Cached `element.classList` reflector per `NodeId` raw value.
    pub class_list_cache: FxHashMap<u32, ObjectId>,
    /// Cached `element.dataset` reflector per `NodeId` raw value.
    pub dataset_cache: FxHashMap<u32, ObjectId>,
}

impl HostObjArena {
    pub fn alloc(&mut self, data: HostObjData) -> HostHandle {
        let mut data = Some(data);
        while let Some(idx) = self.free.pop() {
            if let Some(slot) = self.entries.get_mut(idx as usize)
                && slot.is_none()
            {
                *slot = data.take();
                return HostHandle::new(idx);
            }
        }
        let idx = self.entries.len() as u32;
        self.entries.push(data.take());
        HostHandle::new(idx)
    }

    #[inline]
    pub fn get(&self, h: HostHandle) -> Option<&HostObjData> {
        self.entries.get(h.raw() as usize).and_then(|o| o.as_ref())
    }

    #[inline]
    pub fn get_mut(&mut self, h: HostHandle) -> Option<&mut HostObjData> {
        self.entries
            .get_mut(h.raw() as usize)
            .and_then(|o| o.as_mut())
    }

    pub fn remove(&mut self, h: HostHandle) -> Option<HostObjData> {
        let idx = h.raw() as usize;
        let data = self.entries.get_mut(idx)?.take()?;
        while matches!(self.entries.last(), Some(None)) {
            self.entries.pop();
        }
        if idx < self.entries.len() {
            self.free.push(h.raw());
        }
        Some(data)
    }

    pub fn visit_roots(&self, visit: &mut dyn FnMut(Value)) {
        for entry in self.entries.iter().flatten() {
            if let HostObjData::TreeWalker { filter, .. } = entry
                && filter.is_object()
            {
                visit(*filter);
            }
        }
    }

    pub fn clear_node_caches(&mut self) {
        self.style_cache.clear();
        self.class_list_cache.clear();
        self.dataset_cache.clear();
    }
}

/// Pending JS timer / rAF / rIC task queued from page JS.
pub struct TimerEntry {
    pub id: u32,
    pub due_ms: f64,
    pub interval_ms: Option<f64>,
    pub callback: Value,
    pub args: Vec<Value>,
    pub is_raf: bool,
    pub cancelled: bool,
}

#[derive(Default)]
pub struct TimerQueue {
    pub next_id: u32,
    pub now_ms: f64,
    pub entries: Vec<TimerEntry>,
}

impl TimerQueue {
    pub fn schedule(
        &mut self,
        delay_ms: f64,
        interval_ms: Option<f64>,
        callback: Value,
        args: Vec<Value>,
        is_raf: bool,
    ) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.entries.push(TimerEntry {
            id,
            due_ms: self.now_ms + delay_ms.max(0.0),
            interval_ms,
            callback,
            args,
            is_raf,
            cancelled: false,
        });
        id
    }

    pub fn cancel(&mut self, id: u32) {
        for e in &mut self.entries {
            if e.id == id {
                e.cancelled = true;
            }
        }
    }

    pub fn visit_roots(&self, visit: &mut dyn FnMut(Value)) {
        for e in &self.entries {
            if !e.cancelled {
                visit(e.callback);
                for &a in &e.args {
                    visit(a);
                }
            }
        }
    }

    /// Pops the next due (or earliest pending if `advance_clock` is true) timer entry,
    /// advancing the virtual clock by at most `max_advance_ms`.
    pub fn pop_next(&mut self, advance_clock: bool, max_advance_ms: f64) -> Option<TimerEntry> {
        self.entries.retain(|e| !e.cancelled);
        let limit = self.now_ms + max_advance_ms.max(0.0);
        let best_idx = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if advance_clock {
                    e.due_ms <= limit
                } else {
                    e.due_ms <= self.now_ms
                }
            })
            .min_by(|(_, a), (_, b)| {
                a.due_ms
                    .partial_cmp(&b.due_ms)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.id.cmp(&b.id))
            })
            .map(|(i, _)| i)?;
        let entry = self.entries.remove(best_idx);
        if entry.due_ms > self.now_ms {
            self.now_ms = entry.due_ms;
        }
        Some(entry)
    }
}

/// Large JS/CSS bodies are released after one script/stylesheet fetch so the allocator can reuse
/// their pages; smaller entries stay cached for repeat reads.
const ONE_SHOT_RESOURCE_BYTES: usize = 32 * 1024;
/// Maximum retained console lines and stylesheet hrefs so a chatty page cannot grow unbounded.
const MAX_CONSOLE_ENTRIES: usize = 1024;
const MAX_PENDING_STYLE_HREFS: usize = 512;

/// Returns true when a preloaded resource is a JS or CSS asset that one-shot loaders can release.
fn is_script_or_style(content_type: &str, url: &str) -> bool {
    let ct = content_type.split(';').next().unwrap_or("").trim();
    if ct.eq_ignore_ascii_case("text/css")
        || ct.eq_ignore_ascii_case("text/javascript")
        || ct.eq_ignore_ascii_case("application/javascript")
        || ct.eq_ignore_ascii_case("application/x-javascript")
        || ct.eq_ignore_ascii_case("application/ecmascript")
        || ct.eq_ignore_ascii_case("text/ecmascript")
        || ct.eq_ignore_ascii_case("module")
    {
        return true;
    }
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit('/')
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    [".js", ".mjs", ".css"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

/// Offline / embedder I/O resource map & callbacks (used by tests and the thin workerd shell).
pub struct FetchResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

/// One in-flight async `fetch()` waiting for the host to call `__ks.deliverFetch`.
pub struct PendingFetch {
    pub id: u32,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub resolve_fn: Value,
    pub reject_fn: Value,
    pub emitted: bool,
}

/// One in-flight `crypto.subtle` operation awaiting host delivery.
pub struct PendingCrypto {
    pub id: u32,
    pub op: String,
    pub args_json: String,
    pub emitted: bool,
}

/// One dynamic `<script src>` or `<link rel=stylesheet>` awaiting host delivery.
#[derive(Clone, Debug)]
pub struct PendingResourceLoad {
    pub id: u32,
    pub node_raw: u32,
    pub url: String,
    pub is_module: bool,
}

/// One in-flight async `XMLHttpRequest` waiting for the host to call `__ks.deliverXhr`.
pub struct PendingXhr {
    pub id: u32,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub xhr_obj: Value,
    pub emitted: bool,
}

/// Outbound dedicated-worker event awaiting the host bridge.
pub enum WorkerOutboundEvent {
    Create { worker_id: u32, url: String },
    PostMessage { worker_id: u32, data_json: String },
    Terminate { worker_id: u32 },
}

/// Outbound WebSocket operation awaiting the host bridge.
pub enum WsOutboundEvent {
    Open {
        id: u32,
        url: String,
        protocols: Vec<String>,
    },
    Send {
        id: u32,
        text: Option<String>,
        data: Option<Vec<u8>>,
    },
    Close {
        id: u32,
        code: u16,
        reason: String,
    },
}

/// Live page `WebSocket` awaiting host event delivery.
pub struct WsConnection {
    pub obj: Value,
    pub buffered: usize,
}

/// Dynamic observer state owned by `observers.rs` (Mutation/Resize/IntersectionObserver).
#[derive(Default)]
pub struct ObserverRegistry {
    pub next_id: u32,
    pub mutation_observers: Vec<MutationObserverEntry>,
    pub resize_observers: Vec<ResizeObserverEntry>,
    pub intersection_observers: Vec<IntersectionObserverEntry>,
    pub pending_mutation_delivery: bool,
}

pub struct MutationObserverEntry {
    pub id: u32,
    pub callback: Value,
    pub observer_obj: Value,
    pub targets: Vec<MutationTarget>,
    pub queue: Vec<MutationRecordData>,
}

#[derive(Clone, Copy, Debug)]
pub struct MutationTarget {
    pub node: NodeId,
    pub child_list: bool,
    pub attributes: bool,
    pub character_data: bool,
    pub subtree: bool,
    pub attribute_old_value: bool,
    pub character_data_old_value: bool,
}

#[derive(Clone, Debug)]
pub struct MutationRecordData {
    pub kind: &'static str,
    pub target: NodeId,
    pub added_nodes: Vec<NodeId>,
    pub removed_nodes: Vec<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub attribute_name: Option<String>,
    pub old_value: Option<String>,
}

pub struct ResizeObserverEntry {
    pub id: u32,
    pub callback: Value,
    pub observer_obj: Value,
    pub targets: Vec<(NodeId, (f32, f32))>,
}

pub struct IntersectionObserverEntry {
    pub id: u32,
    pub callback: Value,
    pub observer_obj: Value,
    pub root: Option<NodeId>,
    pub root_margin: String,
    pub thresholds: Vec<f64>,
    pub targets: Vec<(NodeId, bool)>,
}

impl ObserverRegistry {
    pub fn visit_roots(&self, visit: &mut dyn FnMut(Value)) {
        for m in &self.mutation_observers {
            visit(m.callback);
            if !m.targets.is_empty() || !m.queue.is_empty() {
                visit(m.observer_obj);
            }
        }
        for r in &self.resize_observers {
            visit(r.callback);
            if !r.targets.is_empty() {
                visit(r.observer_obj);
            }
        }
        for i in &self.intersection_observers {
            visit(i.callback);
            if !i.targets.is_empty() {
                visit(i.observer_obj);
            }
        }
    }

    pub fn clear(&mut self) {
        self.next_id = 0;
        self.mutation_observers.clear();
        self.resize_observers.clear();
        self.intersection_observers.clear();
        self.pending_mutation_delivery = false;
    }
}

/// One same-document navigation record awaiting upstream host reporting.
#[derive(Clone, Debug)]
pub struct SameDocNavRecord {
    pub url: String,
    pub previous_url: String,
    pub navigation_type: &'static str,
    pub kind: &'static str,
    pub history_handling: Option<&'static str>,
    pub history_delta: Option<i32>,
}

/// One Web Storage mutation recorded for upstream host sync.
#[derive(Clone, Debug)]
pub enum StorageEventOp {
    Set { key: String, value: String },
    Remove { key: String },
    Clear,
}

/// A recorded storage change tagged with its area.
#[derive(Clone, Debug)]
pub struct StorageEventRecord {
    pub is_session: bool,
    pub op: StorageEventOp,
}

/// Active text-control drag selection.
#[derive(Clone, Copy, Debug)]
pub struct TextDragSelection {
    pub node: NodeId,
    pub anchor: usize,
}

/// Complete per-page Drop-V8 runtime state.
pub type FetchHook = Box<dyn FnMut(&str, &str) -> Option<FetchResponse>>;

pub struct WaveWindState {
    pub page: WavePage,
    pub strings: StringBridge,
    pub events: EventRegistry,
    pub reflectors: ReflectorTable,
    pub protos: Protos,
    pub host_objs: HostObjArena,
    pub timers: TimerQueue,
    pub observers: ObserverRegistry,
    // Window / Navigation / Environment state
    pub url: Url,
    pub referrer: String,
    pub cookie: String,
    pub user_agent: String,
    pub ready_state: &'static str,
    pub current_script: Option<NodeId>,
    pub local_storage: FxHashMap<String, String>,
    pub session_storage: FxHashMap<String, String>,
    /// Web Storage mutations awaiting upstream host drain.
    pub storage_events: Vec<StorageEventRecord>,
    pub local_storage_seq: u64,
    pub session_storage_seq: u64,
    /// Text-control selection drag in progress, if any.
    pub text_drag_selection: Option<TextDragSelection>,
    /// Element currently holding pointer lock, if any.
    pub pointer_lock_element: Option<NodeId>,
    /// Last mouse event position in CSS pixels, for `mousemove` movement deltas.
    pub last_mouse_pos: Option<(f64, f64)>,
    pub history_stack: Vec<(String, Value)>,
    pub history_index: usize,
    pub history_before: usize,
    pub history_after: usize,
    pub history_length_override: Option<usize>,
    /// Same-document navigation records awaiting host event drain.
    pub same_doc_navigations: Vec<SameDocNavRecord>,
    /// History traversal deltas that leave the local history stack.
    pub pending_history_traversals: Vec<i32>,
    pub console_logs: Vec<String>,
    /// Console messages with their level (`log`, `warn`, ...) for host event draining.
    pub console_entries: Vec<(String, String)>,
    /// `document.cookie = ...` writes recorded for host sync.
    pub cookie_writes: Vec<String>,
    /// Host binding calls `(name, payload)` recorded for host dispatch.
    pub binding_calls: Vec<(String, String)>,
    /// Names installed via `__ks.installBindings`, re-installed on each page load.
    pub binding_names: Vec<String>,
    /// Init scripts evaluated before page `<script>` tags on each load.
    pub init_scripts: Vec<String>,
    /// Enables async host-bridged `fetch()` when no local resource matches.
    pub async_fetch_enabled: bool,
    /// Pending async fetches awaiting `__ks.deliverFetch`.
    pub pending_fetches: Vec<PendingFetch>,
    /// Monotonic id source for `PendingFetch`.
    pub next_fetch_id: u32,
    /// Pending async XHRs awaiting `__ks.deliverXhr`.
    pub pending_xhrs: Vec<PendingXhr>,
    /// Monotonic id source for `PendingXhr`.
    pub next_xhr_id: u32,
    /// Pending `crypto.subtle` ops awaiting `__ks.deliverCryptoResult`.
    pub pending_crypto: Vec<PendingCrypto>,
    /// Monotonic id source for `PendingCrypto`.
    pub next_crypto_id: u32,
    /// Outbound WebSocket operations awaiting host drain.
    pub ws_events: Vec<WsOutboundEvent>,
    /// Live page WebSocket objects keyed by WebSocket id.
    pub ws_connections: FxHashMap<u32, WsConnection>,
    /// Monotonic id source for page WebSockets.
    pub next_ws_id: u32,
    /// Live dedicated Worker objects keyed by `w{id}`.
    pub workers: FxHashMap<String, Value>,
    /// Monotonic id source for dedicated workers.
    pub next_worker_id: u32,
    /// Outbound worker events awaiting host drain.
    pub worker_events: Vec<WorkerOutboundEvent>,
    pub errors: Vec<String>,
    pub custom_elements: FxHashMap<String, Value>,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub random_seed: u64,
    /// SplitMix64 state backing `Math.random()`; persists across navigations.
    pub rng_state: u64,
    /// Host date base in ms for `Date.now()` / `HostHooks::now_ms`; 0 means unseeded.
    pub date_base_ms: f64,
    /// Preloaded offline subresources (`url -> FetchResponse`) for hermetic recordings & tests.
    pub preloaded_resources: FxHashMap<String, FetchResponse>,
    /// Per-page image and author `@font-face` resource store (cleared on each load).
    pub resources: crate::resources::ResourceStore,
    /// Optional dynamic fetch callback (e.g. from workerd thin shell).
    pub fetch_hook: Option<FetchHook>,
    /// Window global object id.
    pub window_obj: Option<ObjectId>,
    /// Cached `location` / `history` / `navigator` / `performance` / `selection` objects.
    pub location_obj: Option<ObjectId>,
    pub history_obj: Option<ObjectId>,
    pub local_storage_obj: Option<ObjectId>,
    pub session_storage_obj: Option<ObjectId>,
    pub selection_obj: Option<ObjectId>,
    /// Script elements discovered during dynamic DOM insertion that should execute.
    pub pending_scripts: Vec<NodeId>,
    /// `<link rel="stylesheet">` elements dynamically inserted that need a `load` event.
    pub pending_links: Vec<NodeId>,
    /// Dynamic external scripts awaiting host fetch and delivery.
    pub pending_script_loads: Vec<PendingResourceLoad>,
    /// Dynamic stylesheets awaiting host fetch and delivery.
    pub pending_style_loads: Vec<PendingResourceLoad>,
    /// Dynamic `<img src>` elements (including detached ones) awaiting host fetch and delivery.
    pub pending_image_loads: Vec<PendingResourceLoad>,
    /// Ids of `pending_image_loads` already emitted to the host, so drains do not repeat them.
    pub dispatched_image_loads: FxHashSet<u32>,
    /// Monotonic id source for pending script and style loads.
    pub next_resource_load_id: u32,
    /// Dynamic stylesheet hrefs whose local resource lookup missed.
    pub pending_style_hrefs: Vec<String>,
    /// Stylesheet link nodes already queued for load or already loaded.
    pub handled_style_nodes: FxHashSet<u32>,
    /// Set when `document.open`/`document.close` replaces the document, so the host replays load.
    pub document_reopened: bool,
    /// Set when initial `load_page` deferred `DOMContentLoaded`/`load` for async `document.write`
    /// `<script src=...>` loads to finish executing first.
    pub deferred_dom_ready: bool,
}

/// Resolves `raw` against the document URL, falling back to an absolute parse.
pub(crate) fn resolve_against(base: &Url, raw: &str) -> String {
    base.join(raw)
        .ok()
        .or_else(|| Url::parse(raw).ok())
        .map(|url| url.to_string())
        .unwrap_or_else(|| raw.to_owned())
}

/// Decodes a base64 payload, ignoring characters outside the alphabet.
pub(crate) fn base64_decode(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    out
}

/// Decodes a base64 `data:` URL payload.
pub(crate) fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let (meta, payload) = url.strip_prefix("data:")?.split_once(',')?;
    if !meta.to_ascii_lowercase().ends_with(";base64") {
        return None;
    }
    Some(base64_decode(payload))
}

/// Fetches one subresource's bytes from a data URL, preloaded responses or the fetch hook.
pub(crate) fn fetch_bytes(
    preloaded: &FxHashMap<String, FetchResponse>,
    fetch_hook: &mut Option<FetchHook>,
    url: &str,
) -> Option<Vec<u8>> {
    if let Some(bytes) = decode_data_url(url) {
        return Some(bytes);
    }
    let base = url.split_once('#').map_or(url, |(base, _)| base);
    let response = preloaded.get(url).or_else(|| preloaded.get(base));
    if let Some(response) = response
        && response.status < 400
        && !response.body.is_empty()
    {
        return Some(response.body.clone());
    }
    if let Some(hook) = fetch_hook.as_mut()
        && let Some(response) = hook("GET", url)
        && response.status < 400
        && !response.body.is_empty()
    {
        return Some(response.body);
    }
    None
}

impl WaveWindState {
    pub fn new(vm: &mut Vm, width: f32, height: f32) -> Self {
        let url = Url::parse("about:blank").expect("valid about:blank");
        let strings = StringBridge::new(vm);
        Self {
            page: WavePage::new(width, height),
            strings,
            events: EventRegistry::default(),
            reflectors: ReflectorTable::default(),
            protos: Protos::default(),
            host_objs: HostObjArena::default(),
            timers: TimerQueue::default(),
            observers: ObserverRegistry::default(),
            url,
            referrer: String::new(),
            cookie: String::new(),
            user_agent: "Kitesurf/0.0.1".to_owned(),
            ready_state: "loading",
            current_script: None,
            local_storage: FxHashMap::default(),
            session_storage: FxHashMap::default(),
            storage_events: Vec::new(),
            local_storage_seq: 0,
            session_storage_seq: 0,
            text_drag_selection: None,
            pointer_lock_element: None,
            last_mouse_pos: None,
            history_stack: vec![("about:blank".to_owned(), Value::NULL)],
            history_index: 0,
            history_before: 0,
            history_after: 0,
            history_length_override: None,
            same_doc_navigations: Vec::new(),
            pending_history_traversals: Vec::new(),
            console_logs: Vec::new(),
            console_entries: Vec::new(),
            cookie_writes: Vec::new(),
            binding_calls: Vec::new(),
            binding_names: Vec::new(),
            init_scripts: Vec::new(),
            async_fetch_enabled: false,
            pending_fetches: Vec::new(),
            next_fetch_id: 0,
            pending_xhrs: Vec::new(),
            next_xhr_id: 0,
            pending_crypto: Vec::new(),
            next_crypto_id: 0,
            ws_events: Vec::new(),
            ws_connections: FxHashMap::default(),
            next_ws_id: 0,
            workers: FxHashMap::default(),
            next_worker_id: 0,
            worker_events: Vec::new(),
            errors: Vec::new(),
            custom_elements: FxHashMap::default(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            random_seed: 0x9E37_79B9_7F4A_7C15,
            rng_state: 0x9E37_79B9_7F4A_7C15,
            date_base_ms: 0.0,
            preloaded_resources: FxHashMap::default(),
            resources: crate::resources::ResourceStore::default(),
            fetch_hook: None,
            window_obj: None,
            location_obj: None,
            history_obj: None,
            local_storage_obj: None,
            session_storage_obj: None,
            selection_obj: None,
            pending_scripts: Vec::new(),
            pending_links: Vec::new(),
            pending_script_loads: Vec::new(),
            pending_style_loads: Vec::new(),
            pending_image_loads: Vec::new(),
            dispatched_image_loads: FxHashSet::default(),
            next_resource_load_id: 0,
            pending_style_hrefs: Vec::new(),
            handled_style_nodes: FxHashSet::default(),
            document_reopened: false,
            deferred_dom_ready: false,
        }
    }

    /// Returns or lazily allocates the 32-byte `Class0` `ObjectKind::DomNode` reflector for `node`.
    #[inline]
    pub fn wrap_node(&mut self, vm: &mut Vm, node: NodeId) -> Value {
        if let Some(obj) = self.reflectors.get(node) {
            return Value::from_object(obj);
        }
        let proto = self.protos.proto_for_node(&self.page, node);
        let obj = vm.alloc_dom_node(u64::from(node.raw()), proto);
        self.reflectors.insert(node, obj);
        Value::from_object(obj)
    }

    #[inline]
    pub fn wrap_opt_node(&mut self, vm: &mut Vm, node: Option<NodeId>) -> Value {
        match node {
            Some(n) => self.wrap_node(vm, n),
            None => Value::NULL,
        }
    }

    /// Extracts the `NodeId` from a `DomNode` JS receiver value.
    #[inline]
    pub fn unwrap_node(vm: &Vm, value: Value) -> Option<NodeId> {
        let obj = value.as_object()?;
        let payload = vm.dom_node_payload(obj)?;
        NodeId::from_raw(payload as u32)
    }

    pub fn next_random_u64(&mut self) -> u64 {
        let mut x = self.random_seed;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.random_seed = x;
        x
    }

    /// Returns the next SplitMix64 value in `[0, 1)` for `Math.random()`.
    pub fn next_random_f64(&mut self) -> f64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let bits = (z ^ (z >> 31)) >> 11;
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    pub fn resolve_url(&self, raw: &str) -> Option<Url> {
        self.url.join(raw).ok().or_else(|| Url::parse(raw).ok())
    }

    pub fn fetch_resource(&mut self, method: &str, url: &str) -> Option<FetchResponse> {
        let resolved = self
            .resolve_url(url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| url.to_owned());
        if let Some(response) = self.resources.fetch_preloaded(&resolved) {
            return Some(response);
        }
        if let Some((base, _)) = resolved.split_once('#')
            && let Some(response) = self.resources.fetch_preloaded(base)
        {
            return Some(response);
        }
        if let Some(r) = self.preloaded_resources.get(&resolved) {
            return Some(FetchResponse {
                status: r.status,
                content_type: r.content_type.clone(),
                body: r.body.clone(),
            });
        }
        // Also try without fragment or query fallback
        if let Some((base, _)) = resolved.split_once('#')
            && let Some(r) = self.preloaded_resources.get(base)
        {
            return Some(FetchResponse {
                status: r.status,
                content_type: r.content_type.clone(),
                body: r.body.clone(),
            });
        }
        if let Some(ref mut hook) = self.fetch_hook
            && let Some(response) = hook(method, &resolved)
        {
            return Some(response);
        }
        if self.async_fetch_enabled
            && method == "GET"
            && self.pending_style_hrefs.len() < MAX_PENDING_STYLE_HREFS
            && !self.pending_style_hrefs.contains(&resolved)
        {
            self.pending_style_hrefs.push(resolved);
        }
        None
    }

    /// Preloads a recorded subresource, copying image/font payloads only when they are retained.
    pub fn preload_slice(&mut self, url: &str, status: u16, content_type: &str, body: &[u8]) {
        if self.resources.matches_preloaded(url, content_type, body) {
            return;
        }
        if crate::resources::is_font_resource(url, content_type) && !self.async_fetch_enabled {
            return;
        }
        let unchanged = self.preloaded_resources.get(url).is_some_and(|r| {
            r.status == status && r.content_type == content_type && r.body == body
        });
        if unchanged {
            return;
        }
        self.insert_preload(
            url.to_owned(),
            status,
            content_type.to_owned(),
            body.to_vec(),
        );
    }

    /// Stores an owned preloaded response, routing images and fonts to the resource store.
    pub fn preload_owned(&mut self, url: String, status: u16, content_type: String, body: Vec<u8>) {
        self.insert_preload(url, status, content_type, body);
    }

    fn insert_preload(&mut self, url: String, status: u16, content_type: String, body: Vec<u8>) {
        if let Some(asset_path) = url.strip_prefix(crate::resources::UA_FONT_PREFIX)
            && asset_path.starts_with("/fonts/")
        {
            self.resources
                .register_ua_font(&mut self.page.text.fonts, asset_path, body);
            return;
        }
        if crate::resources::is_image_resource(&url, &content_type) {
            if !body.is_empty() {
                self.resources
                    .register_preloaded_image(&url, &content_type, body);
            }
            self.preloaded_resources.insert(
                url,
                FetchResponse {
                    status,
                    content_type,
                    body: Vec::new(),
                },
            );
            return;
        }
        if crate::resources::is_font_resource(&url, &content_type) {
            if !self.async_fetch_enabled {
                return;
            }
            if !body.is_empty() {
                self.resources
                    .register_preloaded_font(&url, &content_type, body);
            }
            self.preloaded_resources.insert(
                url,
                FetchResponse {
                    status,
                    content_type,
                    body: Vec::new(),
                },
            );
            return;
        }
        self.preloaded_resources.insert(
            url,
            FetchResponse {
                status,
                content_type,
                body,
            },
        );
    }

    /// Appends a console line to both the host event list and the legacy log buffer, capped.
    pub fn push_console(&mut self, level: &str, line: String) {
        self.console_entries.push((level.to_owned(), line.clone()));
        self.console_logs.push(line);
        if self.console_entries.len() > MAX_CONSOLE_ENTRIES {
            let excess = self.console_entries.len() - MAX_CONSOLE_ENTRIES;
            self.console_entries.drain(0..excess);
        }
        if self.console_logs.len() > MAX_CONSOLE_ENTRIES {
            let excess = self.console_logs.len() - MAX_CONSOLE_ENTRIES;
            self.console_logs.drain(0..excess);
        }
    }

    /// Fetches a subresource for a one-shot `<script>` or `<link rel="stylesheet">` load.
    /// Large JS/CSS bodies are removed from `preloaded_resources` and returned by value, so the
    /// stored copy is neither cloned nor kept alive after the script or stylesheet consumes it.
    pub fn take_script_or_stylesheet(&mut self, method: &str, url: &str) -> Option<FetchResponse> {
        let resolved = self
            .resolve_url(url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| url.to_owned());
        let key = if self.preloaded_resources.contains_key(&resolved) {
            Some(resolved.clone())
        } else if let Some((base, _)) = resolved.split_once('#')
            && self.preloaded_resources.contains_key(base)
        {
            Some(base.to_owned())
        } else {
            None
        };
        if let Some(key) = key {
            let release = self.preloaded_resources.get(&key).is_some_and(|r| {
                r.body.len() >= ONE_SHOT_RESOURCE_BYTES && is_script_or_style(&r.content_type, &key)
            });
            if release {
                return self.preloaded_resources.remove(&key);
            }
            if let Some(r) = self.preloaded_resources.get(&key) {
                return Some(FetchResponse {
                    status: r.status,
                    content_type: r.content_type.clone(),
                    body: r.body.clone(),
                });
            }
        }
        if let Some(ref mut hook) = self.fetch_hook {
            return hook(method, &resolved);
        }
        None
    }

    pub fn visit_roots(&self, vm: &Vm, visit: &mut dyn FnMut(Value)) {
        self.strings.visit_roots(visit);
        self.events.visit_roots(visit);
        self.protos.visit_roots(visit);
        self.reflectors
            .visit_preserved_roots(vm, &self.page, &self.events, visit);
        self.host_objs.visit_roots(visit);
        self.timers.visit_roots(visit);
        self.observers.visit_roots(visit);
        for (_, v) in &self.history_stack {
            if v.is_object() {
                visit(*v);
            }
        }
        for &v in self.custom_elements.values() {
            if v.is_object() {
                visit(v);
            }
        }
        for pending in &self.pending_fetches {
            visit(pending.resolve_fn);
            visit(pending.reject_fn);
        }
        for pending in &self.pending_xhrs {
            visit(pending.xhr_obj);
        }
        for conn in self.ws_connections.values() {
            visit(conn.obj);
        }
        for value in self.workers.values() {
            if value.is_object() {
                visit(*value);
            }
        }
        for id in [
            self.window_obj,
            self.location_obj,
            self.history_obj,
            self.local_storage_obj,
            self.session_storage_obj,
            self.selection_obj,
        ]
        .into_iter()
        .flatten()
        {
            visit(Value::from_object(id));
        }
    }
}

/// `HostHooks<Vm>` adapter bridging Wind's VM, GC, and dynamic host objects to `WaveWindState`.
pub struct WaveWindHost {
    pub state: Rc<RefCell<WaveWindState>>,
}

impl WaveWindHost {
    pub fn new(state: Rc<RefCell<WaveWindState>>) -> Self {
        Self { state }
    }
}

impl HostHooks<Vm> for WaveWindHost {
    fn now_ms(&self) -> f64 {
        let s = self.state.borrow();
        s.date_base_ms + s.timers.now_ms
    }

    fn random_f64(&mut self) -> f64 {
        self.state.borrow_mut().next_random_f64()
    }

    fn visit_roots(&mut self, vm: &Vm, visit: &mut dyn FnMut(Value)) {
        self.state.borrow().visit_roots(vm, visit);
    }

    fn on_dom_node_swept(&mut self, payload: u64) {
        let mut state = self.state.borrow_mut();
        state.reflectors.on_swept(payload);
        if let Some(node) = NodeId::from_raw(payload as u32) {
            state.events.remove_all_for_node(node);
        }
    }

    fn on_host_object_swept(&mut self, h: HostHandle) {
        let mut state = self.state.borrow_mut();
        if let Some(data) = state.host_objs.remove(h) {
            match data {
                HostObjData::MutationObserver { id } => {
                    state.observers.mutation_observers.retain(|e| e.id != id);
                }
                HostObjData::ResizeObserver { id } => {
                    state.observers.resize_observers.retain(|e| e.id != id);
                }
                HostObjData::IntersectionObserver { id } => {
                    state
                        .observers
                        .intersection_observers
                        .retain(|e| e.id != id);
                }
                _ => {}
            }
        }
    }

    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        crate::cssom::host_get_prop(&self.state, vm, h, recv, key)
    }

    fn host_set_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        key: Atom,
        val: Value,
    ) -> Result<bool, JsError> {
        crate::cssom::host_set_prop(&self.state, vm, h, recv, key, val)
    }

    fn host_get_elem(&mut self, vm: &mut Vm, h: HostHandle, idx: u32) -> Result<Value, JsError> {
        crate::cssom::host_get_elem(&self.state, vm, h, idx)
    }

    fn host_set_elem(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        idx: u32,
        val: Value,
    ) -> Result<bool, JsError> {
        crate::cssom::host_set_elem(&self.state, vm, h, idx, val)
    }

    fn host_get_prop_dynamic(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        key: Value,
    ) -> Result<Value, JsError> {
        crate::cssom::host_get_prop_dynamic(&self.state, vm, h, recv, key)
    }

    fn host_has_prop(&mut self, vm: &mut Vm, h: HostHandle, key: Value) -> Result<bool, JsError> {
        crate::cssom::host_has_prop(&self.state, vm, h, key)
    }

    fn host_delete_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Value,
    ) -> Result<bool, JsError> {
        crate::cssom::host_delete_prop(&self.state, vm, h, key)
    }

    fn host_get_own_prop_desc(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        crate::cssom::host_get_own_prop_desc(&self.state, vm, h, key)
    }

    fn host_define_own_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Value,
        desc: PropDesc,
    ) -> Result<bool, JsError> {
        crate::cssom::host_define_own_prop(&self.state, vm, h, key, desc)
    }

    fn host_get_proto(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Option<ObjectId>, JsError> {
        crate::cssom::host_get_proto(&self.state, vm, h)
    }

    fn host_set_proto(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        proto: Option<ObjectId>,
    ) -> Result<bool, JsError> {
        crate::cssom::host_set_proto(&self.state, vm, h, proto)
    }

    fn host_is_extensible(&mut self, vm: &mut Vm, h: HostHandle) -> Result<bool, JsError> {
        crate::cssom::host_is_extensible(&self.state, vm, h)
    }

    fn host_own_keys(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Vec<Value>, JsError> {
        crate::cssom::host_own_keys(&self.state, vm, h)
    }
}

// ---------------------------------------------------------------------------
// Wind prototype / property / array construction helpers
// ---------------------------------------------------------------------------

/// Creates a prototype object inheriting from `parent_proto` (or `Object.prototype`).
pub fn make_proto(vm: &mut Vm, parent_proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = parent_proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class0, header)
}

/// Allocates a host object with custom prototype `proto` and handle `h`.
pub fn alloc_host_with_proto(vm: &mut Vm, h: HostHandle, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Host);
    header.proto = proto.or(vm.intrinsics.object_proto);
    header.payload = u64::from(h.raw());
    vm.heap.alloc_object(SlabClass::Class0, header)
}

/// Defines a writable, configurable, non-enumerable method on `target`.
#[inline(never)]
pub fn install_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    func: NativeFnPtr,
) {
    let atom = vm.intern(name);
    let f = vm.register_native(atom, func);
    let key = intern_js_str(vm, name);
    let desc = PropDesc::data(f, true, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), key, &desc);
}

/// Defines an accessor property (`getter`, optional `setter`) on `target`.
#[inline(never)]
pub fn install_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    getter: Option<NativeFnPtr>,
    setter: Option<NativeFnPtr>,
) {
    let atom = vm.intern(name);
    let get = getter.map(|f| vm.register_native(atom, f));
    let set = setter.map(|f| vm.register_native(atom, f));
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get,
        set,
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), key, &desc);
}

/// Defines a data property on `target`.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn install_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) {
    let key = intern_js_str(vm, name);
    let desc = PropDesc::data(value, writable, enumerable, configurable);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), key, &desc);
}

/// Stores engine-private global state that page scripts cannot name or enumerate.
pub fn declare_private_global(vm: &mut Vm, name: &str, value: Value) {
    let atom = vm.private_atom(name);
    vm.declare_hidden(atom, value);
}

/// Reads engine-private global state stored with `declare_private_global`.
pub fn private_global(vm: &mut Vm, name: &str) -> Option<Value> {
    let atom = vm.private_atom(name);
    vm.hidden_global(atom)
}

/// Returns the unreachable object that carries engine hooks and state shared with JS closures.
pub fn hooks_object(vm: &mut Vm) -> Value {
    if let Some(value) = private_global(vm, "__ks_hooks") {
        return value;
    }
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = None;
    let id = vm.heap.alloc_object(SlabClass::Class2, header);
    let value = Value::from_object(id);
    declare_private_global(vm, "__ks_hooks", value);
    for (name, func) in [
        ("slotGet", js_hidden_slot_get as NativeFnPtr),
        ("slotSet", js_hidden_slot_set as NativeFnPtr),
        ("slotHas", js_hidden_slot_has as NativeFnPtr),
        ("slotDelete", js_hidden_slot_delete as NativeFnPtr),
    ] {
        let atom = vm.intern(name);
        let native = vm.register_native(atom, func);
        let _ = wind::vm::define_hidden_slot(vm, id, atom, native);
    }
    value
}

fn hidden_slot_atom(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> Atom {
    let name = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let text = crate::binding_macros::js_to_string(vm, host, name).unwrap_or_default();
    vm.private_atom(&text)
}

fn js_hidden_slot_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(id) = args.first().copied().and_then(Value::as_object) else {
        return Ok(Value::UNDEFINED);
    };
    let atom = hidden_slot_atom(vm, host, args);
    Ok(wind::vm::get_property(vm, host, Value::from_object(id), atom).unwrap_or(Value::UNDEFINED))
}

fn js_hidden_slot_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(id) = args.first().copied().and_then(Value::as_object) else {
        return Ok(Value::UNDEFINED);
    };
    let atom = hidden_slot_atom(vm, host, args);
    let value = args.get(2).copied().unwrap_or(Value::UNDEFINED);
    let _ = wind::vm::define_hidden_slot(vm, id, atom, value);
    Ok(Value::UNDEFINED)
}

fn js_hidden_slot_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(id) = args.first().copied().and_then(Value::as_object) else {
        return Ok(Value::FALSE);
    };
    let atom = hidden_slot_atom(vm, host, args);
    let present = wind::vm::get_property(vm, host, Value::from_object(id), atom)
        .map(|value| !value.is_undefined())
        .unwrap_or(false);
    Ok(if present { Value::TRUE } else { Value::FALSE })
}

fn js_hidden_slot_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(id) = args.first().copied().and_then(Value::as_object) else {
        return Ok(Value::FALSE);
    };
    let atom = hidden_slot_atom(vm, host, args);
    let present = wind::vm::get_property(vm, host, Value::from_object(id), atom)
        .map(|value| !value.is_undefined())
        .unwrap_or(false);
    let _ = wind::vm::define_hidden_slot(vm, id, atom, Value::UNDEFINED);
    Ok(if present { Value::TRUE } else { Value::FALSE })
}

pub fn hooks_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: &str) -> Value {
    let hooks = hooks_object(vm);
    let key_value = intern_js_str(vm, key);
    match wind::vm::get_own_property_desc(vm, host, hooks, key_value) {
        Ok(Some(desc)) if !desc.is_accessor() => desc.value.unwrap_or(Value::UNDEFINED),
        _ => Value::UNDEFINED,
    }
}

pub fn hooks_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: &str, value: Value) {
    let hooks = hooks_object(vm);
    let key_value = intern_js_str(vm, key);
    let desc = PropDesc::data(value, true, true, true);
    let _ = wind::vm::define_own_property(vm, host, hooks, key_value, &desc);
}

/// Defines a constructor function on the global object wired to `proto` (`ctor.prototype = proto`
/// and `proto.constructor = ctor`).
#[inline(never)]
pub fn install_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    proto: ObjectId,
    ctor_fn: NativeFnPtr,
) -> ObjectId {
    let atom = vm.intern(name);
    let ctor_val = vm.register_native(atom, ctor_fn);
    let ctor_id = ctor_val.as_object().expect("native fn is object");
    install_data(
        vm,
        host,
        ctor_id,
        "prototype",
        Value::from_object(proto),
        false,
        false,
        false,
    );
    install_data(vm, host, proto, "constructor", ctor_val, true, false, true);
    let global = vm.global_object.expect("global object");
    install_data(vm, host, global, name, ctor_val, true, false, true);
    ctor_id
}

/// Allocates a JS Array containing `items` (with optional custom prototype such as `NodeList`).
pub fn make_js_array(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    items: &[Value],
    proto: Option<ObjectId>,
) -> Value {
    let elems = vm
        .heap
        .alloc_elements(ElementsKind::PackedValues(items.to_vec()));
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.proto = proto.or(vm.intrinsics.array_proto);
    header.elements = Some(elems);
    header.shape = ShapeId::EMPTY;
    let arr_id = vm.heap.alloc_object(SlabClass::Class0, header);
    Value::from_object(arr_id)
}

/// Helper to create a `DOMRect` plain JS object `{x, y, width, height, top, right, bottom, left}`.
pub fn make_dom_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Value {
    let proto = with_state(|s| s.protos.dom_rect);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(SlabClass::Class0, header);
    install_data(vm, host, id, "x", Value::from_number(x), true, true, true);
    install_data(vm, host, id, "y", Value::from_number(y), true, true, true);
    install_data(
        vm,
        host,
        id,
        "width",
        Value::from_number(width),
        true,
        true,
        true,
    );
    install_data(
        vm,
        host,
        id,
        "height",
        Value::from_number(height),
        true,
        true,
        true,
    );
    install_data(vm, host, id, "top", Value::from_number(y), true, true, true);
    install_data(
        vm,
        host,
        id,
        "left",
        Value::from_number(x),
        true,
        true,
        true,
    );
    install_data(
        vm,
        host,
        id,
        "right",
        Value::from_number(x + width),
        true,
        true,
        true,
    );
    install_data(
        vm,
        host,
        id,
        "bottom",
        Value::from_number(y + height),
        true,
        true,
        true,
    );
    Value::from_object(id)
}

#[inline]
pub fn type_error(msg: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, msg)
}
