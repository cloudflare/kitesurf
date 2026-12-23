// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared V8 handle table, interned key table, and parked-VM reentry slots.

use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};

use js_sys::{Array, Function, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wind::error::JsError;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::buffers::{BinaryIntrinsics, BinaryState};
use super::classes::V8Classes;
use super::convert::name_to_v8;
use super::glue::{self, ObjectIds, V8Kind, classify, object_id};
use super::gray::GrayState;
use crate::js::wind_bridge::BridgeCaches;

pub(crate) type SharedRef = Rc<RefCell<Shared>>;

pub(super) const DEAD_COMP: u32 = u32::MAX; // marker for a dead weak entry

enum Held {
    Strong(JsValue),
    Weak {
        weak: js_sys::WeakRef<JsValue>,
        comp: u32,
    },
}

/// One V8 value held behind a Wind host handle.
pub(crate) struct HandleEntry {
    held: RefCell<Held>,
}

impl HandleEntry {
    fn strong(value: JsValue) -> Self {
        Self {
            held: RefCell::new(Held::Strong(value)),
        }
    }

    pub(super) fn strong_value(&self) -> Option<JsValue> {
        match &*self.held.borrow() {
            Held::Strong(value) => Some(value.clone()),
            Held::Weak { .. } => None,
        }
    }

    pub(super) fn is_weak(&self) -> bool {
        matches!(&*self.held.borrow(), Held::Weak { .. })
    }

    pub(super) fn weak_comp(&self) -> Option<u32> {
        match &*self.held.borrow() {
            Held::Weak { comp, .. } => Some(*comp),
            Held::Strong(_) => None,
        }
    }

    pub(super) fn demote(&self, comp: u32) -> bool {
        let mut held = self.held.borrow_mut();
        let weak = match &*held {
            Held::Strong(value) => {
                if !value.is_object() && !value.is_function() {
                    return false;
                }
                glue::new_weak_ref(value)
            }
            Held::Weak { .. } => return false,
        };
        *held = Held::Weak { weak, comp };
        true
    }

    pub(super) fn strengthen(&self, comp: u32) -> bool {
        let target = {
            let held = self.held.borrow();
            let Held::Weak {
                weak,
                comp: entry_comp,
            } = &*held
            else {
                return false;
            };
            if *entry_comp != comp {
                return false;
            }
            glue::deref(weak)
        };
        let mut held = self.held.borrow_mut();
        match target {
            Some(value) => {
                *held = Held::Strong(value);
                false
            }
            None => {
                if let Held::Weak {
                    comp: entry_comp, ..
                } = &mut *held
                {
                    *entry_comp = DEAD_COMP;
                }
                true
            }
        }
    }

    fn alive_value(&self) -> Option<JsValue> {
        match &*self.held.borrow() {
            Held::Strong(value) => Some(value.clone()),
            Held::Weak { weak, .. } => glue::deref(weak),
        }
    }

    pub(super) fn weak_mark(&self) -> Option<bool> {
        match &*self.held.borrow() {
            Held::Strong(_) => None,
            Held::Weak { comp, .. } => Some(*comp == DEAD_COMP),
        }
    }
}

/// One Wind value exposed to V8 through a Proxy.
pub(crate) struct ProxyEntry {
    pub value: Value,
    pub root: u32,
}

pub(crate) struct ProxySlot {
    pub id: u32,
    pub weak: js_sys::WeakRef<JsValue>,
}

/// The holder that roots the name strings of one realm, and the names by number.
#[derive(Default)]
pub(crate) struct ReadNames {
    pub holder: Option<(Value, u32)>,
    pub names: Vec<Value>,
}

struct Finalizer {
    registry: JsValue,
    register: Function,
}

impl Finalizer {
    fn new(shared: Weak<RefCell<Shared>>) -> Option<Self> {
        let callback = Closure::<dyn Fn(JsValue)>::own_aborting(move |held: JsValue| {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let Some(raw) = held.as_f64().filter(|id| id.is_finite()) else {
                return;
            };
            if raw < 0.0 || raw > f64::from(u32::MAX) {
                return;
            }
            release_proxy(&shared, raw as u32);
        });
        let callback_js = callback.into_js_value();
        let ctor = Reflect::get(
            &super::global_this(),
            &JsValue::from_str("FinalizationRegistry"),
        )
        .ok()?;
        let ctor: Function = ctor.dyn_into().ok()?;
        let args = Array::of1(&callback_js);
        let registry = Reflect::construct(&ctor, &args).ok()?;
        let register = Reflect::get(&registry, &JsValue::from_str("register")).ok()?;
        let register: Function = register.dyn_into().ok()?;
        Some(Self { registry, register })
    }

    fn track(&self, target: &JsValue, id: u32) {
        let held = JsValue::from_f64(f64::from(id));
        let _ = self.register.call2(&self.registry, target, &held);
    }
}

/// Per-realm V8 bridge state shared by every backend clone and callback in it.
pub(crate) struct Shared {
    pub _hash_seed: u64,
    pub global_handle: u32,
    pub(super) entries: Vec<Option<HandleEntry>>,
    pub free: Vec<u32>,
    pub objects: ObjectIds,
    keys: Vec<Rc<str>>,
    /// V8's strings for the first keys. A page can use any number of keys, so this has a limit.
    key_strings: Vec<Option<JsValue>>,
    key_ids: HashMap<Rc<str>, u32>,
    pub wind_objs: HashMap<u32, ObjectId>,
    pub(crate) binary: BinaryState,
    pub proxy_handles: Vec<Option<ProxyEntry>>,
    proxy_free: Vec<u32>,
    pub proxy_by_target: ObjectIds,
    pub proxy_ids: ObjectIds,
    pub proxy_by_value: HashMap<u64, ProxySlot>,
    pub proxy_handler: Option<JsValue>,
    pub read_names: ReadNames,
    finalizer: Option<Finalizer>,
    pub wind_sym_to_v8: HashMap<u32, JsValue>,
    pub v8_sym_to_wind: js_sys::Map<JsValue, JsValue>,
    pub(super) method_receivers: HashMap<u32, HandleEntry>,
    methods: js_sys::WeakMap<JsValue, JsValue>,
    pub(super) gray: GrayState,
    pub v8_pins: u64,
    pub boa_pins: u64,
    pub released_v8: u64,
    pub released_boa: u64,
    pending_proxy_drops: Vec<u32>,
    pub v8_object_proto: JsValue,
    pub v8_array_proto: JsValue,
    pub v8_function_proto: JsValue,
    pub v8_function_call: JsValue,
    pub v8_function_apply: JsValue,
    pub v8_function_bind: JsValue,
    pub v8_function_to_string: JsValue,
    pub v8_error_proto: JsValue,
    pub v8_error_protos: [JsValue; 6],
    pub v8_queue_microtask: JsValue,
    pub v8_url_search_params: JsValue,
    pub job_callback: JsValue,
    pub v8_classes: Rc<V8Classes>,
    pub v8_errors: Vec<(JsError, JsValue)>,
    pub spare_caches: Vec<BridgeCaches>,
}

const V8_ERROR_LIMIT: usize = 16;
const KEY_STRING_LIMIT: usize = 4096;

/// V8 error subclass names in the index order of the snapshotted intrinsics.
pub(crate) const V8_ERROR_NAMES: [&str; 6] = [
    "TypeError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "EvalError",
    "URIError",
];

#[derive(Clone)]
struct V8IntrinsicSnapshot {
    object_proto: JsValue,
    array_proto: JsValue,
    function_proto: JsValue,
    function_call: JsValue,
    function_apply: JsValue,
    function_bind: JsValue,
    function_to_string: JsValue,
    error_proto: JsValue,
    error_protos: [JsValue; 6],
    queue_microtask: JsValue,
    url_search_params: JsValue,
    classes: Rc<V8Classes>,
    binary: Option<Rc<BinaryIntrinsics>>,
}

pub(super) fn global_value(name: &str) -> JsValue {
    let global = super::global_this();
    js_sys::Reflect::get(&global, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

pub(super) fn prop_of(obj: &JsValue, name: &str) -> JsValue {
    js_sys::Reflect::get(obj, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

/// Looks up the Wind error prototype intrinsic matching a V8 error subclass name.
pub(crate) fn wind_error_intrinsic(vm: &Vm, name: &str) -> Option<ObjectId> {
    match name {
        "TypeError" => vm.intrinsics.type_error_proto,
        "RangeError" => vm.intrinsics.range_error_proto,
        "ReferenceError" => vm.intrinsics.reference_error_proto,
        "SyntaxError" => vm.intrinsics.syntax_error_proto,
        "EvalError" => vm.intrinsics.eval_error_proto,
        "URIError" => vm.intrinsics.uri_error_proto,
        _ => None,
    }
}

pub(super) const V8_ARRAY_METHODS: [&str; 4] = ["entries", "keys", "values", "forEach"];

impl V8IntrinsicSnapshot {
    /// The order of `intrinsics` below is the one that `convert::intrinsic_to_wind` reads.
    fn capture() -> Self {
        let object_ctor = global_value("Object");
        let array_ctor = global_value("Array");
        let function_shim = global_value("Function");
        let error_ctor = global_value("Error");
        let error_ctors = V8_ERROR_NAMES.map(global_value);
        let queue_microtask = global_value("queueMicrotask");
        let object_proto = prop_of(&object_ctor, "prototype");
        let array_proto = prop_of(&array_ctor, "prototype");
        let function_proto = prop_of(&function_shim, "prototype");
        let function_ctor = prop_of(&function_proto, "constructor");
        let error_proto = prop_of(&error_ctor, "prototype");
        let error_protos: [JsValue; 6] =
            std::array::from_fn(|i| prop_of(&error_ctors[i], "prototype"));
        let array_methods = V8_ARRAY_METHODS.map(|name| prop_of(&array_proto, name));
        let (json, math) = (global_value("JSON"), global_value("Math"));
        let mut intrinsics = vec![&object_proto, &array_proto, &function_proto, &error_proto];
        intrinsics.extend(&error_protos);
        intrinsics.extend(&error_ctors);
        intrinsics.extend([&function_ctor, &object_ctor, &array_ctor, &error_ctor]);
        intrinsics.extend(&array_methods);
        intrinsics.extend([&json, &math]);
        let classes = Rc::new(V8Classes::capture(&intrinsics));
        Self {
            queue_microtask,
            url_search_params: global_value("URLSearchParams"),
            object_proto,
            array_proto,
            function_call: prop_of(&function_proto, "call"),
            function_apply: prop_of(&function_proto, "apply"),
            function_bind: prop_of(&function_proto, "bind"),
            function_to_string: prop_of(&function_proto, "toString"),
            function_proto,
            error_proto,
            error_protos,
            classes,
            binary: BinaryIntrinsics::capture(),
        }
    }
}

thread_local! {
    static V8_SNAPSHOT: RefCell<Option<V8IntrinsicSnapshot>> = const { RefCell::new(None) };
    static BRIDGE_EVER_MINTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn bridge_ever_minted() -> bool {
    BRIDGE_EVER_MINTED.with(std::cell::Cell::get)
}

pub(crate) fn snapshot_v8_intrinsics() {
    V8_SNAPSHOT.with(|cell| {
        if cell.borrow().is_none() {
            *cell.borrow_mut() = Some(V8IntrinsicSnapshot::capture());
        }
    });
}

fn current_snapshot() -> V8IntrinsicSnapshot {
    V8_SNAPSHOT.with(|cell| {
        if let Some(snap) = cell.borrow().as_ref() {
            return snap.clone();
        }
        let snap = V8IntrinsicSnapshot::capture();
        *cell.borrow_mut() = Some(snap.clone());
        snap
    })
}

impl Shared {
    /// Builds the state for a realm whose global fallback is `target`.
    pub(crate) fn new(target: JsValue) -> SharedRef {
        let shared = Rc::new(RefCell::new(Self::empty()));
        let finalizer = Finalizer::new(Rc::downgrade(&shared));
        shared.borrow_mut().finalizer = finalizer;
        let job_callback = Closure::<dyn Fn() -> Result<(), JsValue>>::own_aborting({
            let weak = Rc::downgrade(&shared);
            move || run_host_microtask(&weak)
        });
        shared.borrow_mut().job_callback = job_callback.into_js_value();
        let handle = shared.borrow_mut().intern(&target);
        shared.borrow_mut().global_handle = handle;
        shared
    }

    fn empty() -> Self {
        let snap = current_snapshot();
        Self {
            _hash_seed: super::prng::page_hash_seed(),
            global_handle: 0,
            entries: vec![None],
            free: Vec::new(),
            objects: js_sys::WeakMap::new_typed(),
            keys: Vec::new(),
            key_strings: Vec::new(),
            key_ids: HashMap::new(),
            wind_objs: HashMap::new(),
            binary: BinaryState::new(snap.binary),
            proxy_handles: vec![None],
            proxy_free: Vec::new(),
            proxy_by_target: js_sys::WeakMap::new_typed(),
            proxy_ids: js_sys::WeakMap::new_typed(),
            proxy_by_value: HashMap::new(),
            proxy_handler: None,
            read_names: ReadNames::default(),
            finalizer: None,
            wind_sym_to_v8: HashMap::new(),
            v8_sym_to_wind: super::convert::well_known_symbol_ids(),
            method_receivers: HashMap::new(),
            methods: js_sys::WeakMap::new_typed(),
            gray: GrayState::new(),
            v8_pins: 0,
            boa_pins: 0,
            released_v8: 0,
            released_boa: 0,
            pending_proxy_drops: Vec::new(),
            v8_object_proto: snap.object_proto,
            v8_array_proto: snap.array_proto,
            v8_function_proto: snap.function_proto,
            v8_function_call: snap.function_call,
            v8_function_apply: snap.function_apply,
            v8_function_bind: snap.function_bind,
            v8_function_to_string: snap.function_to_string,
            v8_error_proto: snap.error_proto,
            v8_error_protos: snap.error_protos,
            v8_queue_microtask: snap.queue_microtask,
            v8_url_search_params: snap.url_search_params,
            job_callback: JsValue::UNDEFINED,
            v8_classes: snap.classes,
            v8_errors: Vec::new(),
            spare_caches: Vec::new(),
        }
    }

    /// Bundles a converted V8 exception with the original V8 object.
    pub(crate) fn record_v8_error(&mut self, error: JsError, value: &JsValue) {
        self.v8_errors.retain(|(pending, _)| *pending != error);
        if self.v8_errors.len() >= V8_ERROR_LIMIT {
            self.v8_errors.remove(0);
        }
        self.v8_errors.push((error, value.clone()));
    }

    /// Returns the original V8 error object behind a converted engine error.
    pub(crate) fn take_v8_error(&mut self, error: &JsError) -> Option<JsValue> {
        let index = self
            .v8_errors
            .iter()
            .rposition(|(pending, _)| {
                pending.kind == error.kind && pending.message == error.message
            })
            .or_else(|| {
                self.v8_errors
                    .iter()
                    .rposition(|(pending, _)| pending.message == error.message)
            })?;
        Some(self.v8_errors.remove(index).1)
    }

    /// Drops recorded V8 errors once the enclosing Wind call completed.
    pub(crate) fn clear_v8_errors(&mut self) {
        self.v8_errors.clear();
    }

    fn alloc_slot(&mut self) -> u32 {
        if let Some(raw) = self.free.pop() {
            return raw;
        }
        let raw = self.entries.len() as u32;
        self.entries.push(None);
        raw
    }

    /// Returns the stable handle raw value wrapping `value`.
    pub(crate) fn intern(&mut self, value: &JsValue) -> u32 {
        if let Some(raw) = object_id(&self.objects, value) {
            if self.touch_existing(raw) {
                return raw;
            }
        }
        let object_like = value.is_object() || value.is_function();
        let raw = self.pin(value);
        if object_like {
            self.objects.set(value, &JsValue::from_f64(f64::from(raw)));
        }
        raw
    }

    fn pin(&mut self, value: &JsValue) -> u32 {
        let raw = self.alloc_slot();
        self.entries[raw as usize] = Some(HandleEntry::strong(value.clone()));
        self.v8_pins += 1;
        raw
    }

    // A bound read owns just the receiver/function pair. Interning the function first
    // would leave a second pin with no Wind wrapper to release it during collection.
    pub(crate) fn intern_method(&mut self, receiver: &JsValue, value: &JsValue) -> u32 {
        let cached = self.methods.get(receiver);
        let pairs: js_sys::WeakMap<JsValue, JsValue> = if cached.is_undefined() {
            let pairs: js_sys::WeakMap<JsValue, JsValue> = js_sys::WeakMap::new_typed();
            self.methods.set(receiver, pairs.as_ref());
            pairs
        } else {
            cached.unchecked_into()
        };
        if let Some(raw) = pairs.get(value).as_f64() {
            let raw = raw as u32;
            if self.touch_existing(raw) {
                return raw;
            }
        }
        let raw = self.pin(value);
        self.method_receivers
            .insert(raw, HandleEntry::strong(receiver.clone()));
        pairs.set(value, &JsValue::from_f64(f64::from(raw)));
        raw
    }

    /// Returns the V8 value for `raw`, if the slot is live.
    pub(crate) fn lookup(&self, raw: u32) -> Option<JsValue> {
        let entry = self.entries.get(raw as usize)?.as_ref()?;
        if !self.touch_entry(entry) {
            return None;
        }
        entry.strong_value()
    }

    /// Releases a V8 handle slot swept by wind's collector.
    pub(crate) fn release_v8_handle(&mut self, raw: u32) {
        let slot = raw as usize;
        // A page can detach its host prototype, but native calls still need the realm's
        // original receiver. Its handle must not be reused for another object.
        if raw == self.global_handle || slot == 0 || slot >= self.entries.len() {
            return;
        }
        if let Some(entry) = self.entries[slot].take() {
            let value = entry.alive_value();
            if let Some(receiver) = self.method_receivers.remove(&raw) {
                if let (Some(value), Some(receiver)) = (value, receiver.alive_value()) {
                    let pairs: js_sys::WeakMap<JsValue, JsValue> =
                        self.methods.get(&receiver).unchecked_into();
                    pairs.delete(&value);
                }
            } else if let Some(value) = value {
                if value.is_object() || value.is_function() {
                    self.objects.delete(&value);
                }
            }
            self.free.push(raw);
            self.v8_pins = self.v8_pins.saturating_sub(1);
            self.released_v8 += 1;
        }
        self.wind_objs.remove(&raw);
        self.binary.release(raw);
    }

    /// Interns property key text and returns its stable bridge id.
    pub(crate) fn intern_key(&mut self, key: &str) -> u32 {
        if let Some(&id) = self.key_ids.get(key) {
            return id;
        }
        let id = self.keys.len() as u32 + 1;
        let text: Rc<str> = Rc::from(key);
        self.keys.push(text.clone());
        self.key_ids.insert(text, id);
        id
    }

    // A getter can reenter the bridge and intern another key. Keep the text alive
    // without holding a borrow of Shared or copying its bytes on every access.
    pub(crate) fn key_text(&self, key_id: u32) -> Option<Rc<str>> {
        let index = (key_id as usize).checked_sub(1)?;
        self.keys.get(index).cloned()
    }

    /// Returns V8's string for a key. V8 finds a property faster by a string that it has seen.
    pub(super) fn key_string(&mut self, key_id: u32) -> Option<JsValue> {
        let index = (key_id as usize).checked_sub(1)?;
        let text = self.keys.get(index)?;
        if index >= KEY_STRING_LIMIT {
            return Some(name_to_v8(text));
        }
        if index >= self.key_strings.len() {
            self.key_strings.resize(index + 1, None);
        }
        let string = self.key_strings[index].get_or_insert_with(|| name_to_v8(text));
        Some(string.clone())
    }

    pub(crate) fn fast_key(&self, key_id: u32) -> Option<Rc<str>> {
        let index = (key_id as usize).checked_sub(1)?;
        let key = self.keys.get(index)?;
        crate::js::wind_dom_fastpath::is_fast_key(key).then(|| key.clone())
    }

    /// Registers a Wind value behind a fresh proxy id and returns the id.
    pub(crate) fn add_proxy(
        &mut self,
        value: Value,
        root: u32,
        target: &JsValue,
        proxy: &JsValue,
    ) -> u32 {
        BRIDGE_EVER_MINTED.with(|cell| cell.set(true));
        let id = match self.proxy_free.pop() {
            Some(id) => id,
            None => {
                let id = self.proxy_handles.len() as u32;
                self.proxy_handles.push(None);
                id
            }
        };
        self.proxy_handles[id as usize] = Some(ProxyEntry { value, root });
        let id_js = JsValue::from_f64(f64::from(id));
        self.proxy_by_target.set(target, &id_js);
        self.proxy_ids.set(proxy, &id_js);
        let weak: js_sys::WeakRef<JsValue> = glue::new_weak_ref(proxy);
        self.proxy_by_value
            .insert(value.to_bits(), ProxySlot { id, weak });
        self.boa_pins += 1;
        if let Some(finalizer) = &self.finalizer {
            finalizer.track(proxy, id);
        }
        id
    }

    /// Returns the Wind value behind a proxy object minted by this bridge.
    pub(crate) fn proxy_wind_value(&self, value: &JsValue) -> Option<Value> {
        self.proxy_value(object_id(&self.proxy_ids, value)?)
    }

    pub(super) fn classify(&self, value: &JsValue) -> V8Kind {
        let kind = classify(
            &self.proxy_ids,
            self.v8_classes.positions(),
            &self.objects,
            value,
        );
        if let V8Kind::Proxy(id) = kind {
            self.touch_proxy(id);
        }
        kind
    }

    /// Returns the position of a V8 intrinsic in `V8Classes`.
    pub(super) fn intrinsic_position(&self, value: &JsValue) -> Option<u32> {
        object_id(self.v8_classes.positions(), value)
    }

    /// Returns the Wind value stored behind a proxy id.
    pub(crate) fn proxy_value(&self, id: u32) -> Option<Value> {
        let value = self.proxy_handles.get(id as usize)?.as_ref()?.value;
        self.touch_proxy(id);
        Some(value)
    }

    /// Returns the live and released pin counters.
    pub(crate) fn pin_counts(&self) -> (u64, u64, u64, u64) {
        (
            self.v8_pins,
            self.boa_pins,
            self.released_v8,
            self.released_boa,
        )
    }
}

fn take_proxy_root(state: &mut Shared, id: u32) -> Option<u32> {
    let slot = state.proxy_handles.get_mut(id as usize)?;
    let entry = slot.take()?;
    let bits = entry.value.to_bits();
    if state
        .proxy_by_value
        .get(&bits)
        .is_some_and(|proxy| proxy.id == id)
    {
        state.proxy_by_value.remove(&bits);
    }
    state.gray.remove_proxy(id);
    state.proxy_free.push(id); // the finalizer for this id already ran
    state.boa_pins = state.boa_pins.saturating_sub(1);
    state.released_boa += 1;
    Some(entry.root)
}

/// Releases one finalized V8 proxy and drops its Wind value root.
fn release_proxy(shared: &SharedRef, id: u32) {
    let root = match shared.try_borrow_mut() {
        Ok(mut state) => match take_proxy_root(&mut state, id) {
            Some(root) => root,
            None => return,
        },
        Err(_) => {
            super::gray::queue_pending_proxy_release(shared, id);
            return;
        }
    };
    let removed = with_active_vm(shared, false, |vm| {
        vm.host_roots.remove(root);
        drain_pending_proxy_drops(vm, shared);
        true
    });
    if !removed {
        if let Ok(mut state) = shared.try_borrow_mut() {
            state.pending_proxy_drops.push(root);
        }
    }
}

fn drain_pending_proxy_releases(vm: &mut Vm, shared: &SharedRef) {
    let ids = super::gray::take_pending_proxy_releases(shared);
    for id in ids {
        match shared.try_borrow_mut() {
            Ok(mut state) => {
                if let Some(root) = take_proxy_root(&mut state, id) {
                    vm.host_roots.remove(root);
                }
            }
            Err(_) => super::gray::queue_pending_proxy_release(shared, id),
        }
    }
}

/// Drops finalized proxy root slots from the VM's host roots.
pub(crate) fn drain_pending_proxy_drops(vm: &mut Vm, shared: &SharedRef) {
    drain_pending_proxy_releases(vm, shared);
    let dropped = {
        let Ok(mut state) = shared.try_borrow_mut() else {
            return;
        };
        if state.pending_proxy_drops.is_empty() {
            return;
        }
        std::mem::take(&mut state.pending_proxy_drops)
    };
    for root in dropped {
        vm.host_roots.remove(root);
    }
}

fn run_host_microtask(weak: &Weak<RefCell<Shared>>) -> Result<(), JsValue> {
    let Some(shared) = weak.upgrade() else {
        return Ok(());
    };
    super::convert::with_active_host(&shared, Ok(()), |vm, host| {
        let Some(job) = vm.pop_host_microtask() else {
            return Ok(());
        };
        match wind::builtins::promise::run_job(vm, host, job) {
            Ok(_) => {
                let _ = wind::end_microtask_job(vm, host);
                Ok(())
            }
            Err(error) => {
                let rt = super::runtime::RuntimeError::from_js(&error, None, Some(&shared));
                let js = super::error::error_to_js(&rt);
                let _ = wind::end_microtask_job(vm, host);
                super::runtime::fire_exception(vm, &shared, js.clone());
                Err(js)
            }
        }
    })
}

impl Default for Shared {
    fn default() -> Self {
        Self::empty()
    }
}

struct ParkedVm {
    shared: SharedRef,
    vm: VmSlot,
}

/// A realm's Vm while no Rust code runs on it.
enum VmSlot {
    Idle(Box<Vm>),
    /// The Vm of code that is calling V8. Its `VmSwap` keeps the borrow and removes this entry.
    Calling(NonNull<Vm>),
}

impl VmSlot {
    fn get(&self) -> &Vm {
        match self {
            Self::Idle(vm) => vm,
            // SAFETY: the `VmSwap` that made the pointer has the only borrow of the Vm and does
            // not use it before it removes this slot, which has one owner at any time.
            Self::Calling(vm) => unsafe { vm.as_ref() },
        }
    }

    fn get_mut(&mut self) -> &mut Vm {
        match self {
            Self::Idle(vm) => vm,
            // SAFETY: as in `get`.
            Self::Calling(vm) => unsafe { vm.as_mut() },
        }
    }
}

thread_local! {
    static PARKED_VMS: RefCell<Vec<ParkedVm>> = const { RefCell::new(Vec::new()) };
    static CTX_REENTRY_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static CTX_REENTRY_MAX: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static CTX_UNCHAPERONED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(crate) fn reentry_stats() -> (u32, u32, u32) {
    let depth = CTX_REENTRY_DEPTH.with(std::cell::Cell::get);
    let max = CTX_REENTRY_MAX.with(std::cell::Cell::get);
    let unchap = CTX_UNCHAPERONED.with(std::cell::Cell::get);
    (depth, max, unchap)
}

/// Loop iterations allowed per outermost entry before a runaway script is stopped.
const DEFAULT_LOOP_FUEL: u64 = 50_000_000;

/// Makes `vm` available to V8 callbacks for a realm's shared state.
pub(crate) fn return_parked_vm(vm: Vm, shared: &SharedRef) {
    park(VmSlot::Idle(Box::new(vm)), shared);
}

fn park(vm: VmSlot, shared: &SharedRef) {
    PARKED_VMS.with(|slot| {
        let mut stack = slot.borrow_mut();
        debug_assert!(
            !stack
                .iter()
                .any(|parked| Rc::ptr_eq(&parked.shared, shared)),
            "VM parked twice for one realm"
        );
        stack.push(ParkedVm {
            shared: shared.clone(),
            vm,
        });
    });
}

/// Removes the parked Vm belonging to `shared`, if any.
fn take_parked_vm(shared: &SharedRef) -> Option<VmSlot> {
    PARKED_VMS.with(|slot| {
        let mut stack = slot.borrow_mut();
        let index = stack
            .iter()
            .rposition(|parked| Rc::ptr_eq(&parked.shared, shared))?;
        Some(stack.remove(index).vm)
    })
}

/// Drops a parked Vm when its realm is released.
pub(crate) fn discard_parked_vm(shared: &SharedRef) {
    PARKED_VMS.with(|slot| {
        slot.borrow_mut()
            .retain(|parked| !Rc::ptr_eq(&parked.shared, shared));
    });
}

/// Owns a Vm borrowed from the parked slot and returns it on drop.
pub(crate) struct VmLease {
    shared: SharedRef,
    vm: Option<VmSlot>,
}

impl VmLease {
    pub(crate) fn take(shared: &SharedRef) -> Option<Self> {
        let Some(mut vm) = take_parked_vm(shared) else {
            if CTX_REENTRY_DEPTH.with(std::cell::Cell::get) > 0 {
                CTX_UNCHAPERONED.with(|cell| cell.set(cell.get().saturating_add(1)));
            }
            return None;
        };
        let prev = CTX_REENTRY_DEPTH.with(|cell| {
            let cur = cell.get();
            let next = cur.saturating_add(1);
            cell.set(next);
            CTX_REENTRY_MAX.with(|m| {
                if next > m.get() {
                    m.set(next);
                }
            });
            cur
        });
        if prev == 0 {
            vm.get_mut().reset_fuel(DEFAULT_LOOP_FUEL);
        }
        Some(Self {
            shared: shared.clone(),
            vm: Some(vm),
        })
    }

    pub(crate) fn vm(&mut self) -> &mut Vm {
        self.vm.as_mut().expect("VmLease holds a Vm").get_mut()
    }

    pub(crate) fn vm_ref(&self) -> &Vm {
        self.vm.as_ref().expect("VmLease holds a Vm").get()
    }
}

impl Drop for VmLease {
    fn drop(&mut self) {
        if let Some(vm) = self.vm.take() {
            CTX_REENTRY_DEPTH.with(|cell| cell.set(cell.get().saturating_sub(1)));
            park(vm, &self.shared);
        }
    }
}

/// Estimated V8 stack bytes for one crossing, in 512-byte stack-1 weight units.
const CROSSING_STACK_WEIGHT: u32 = 10;
/// Headroom kept free so an outbound crossing can fail before a V8 callback is refused.
const CROSSING_RESERVE_WEIGHT: u32 = 64;

/// Builds the RangeError returned when a crossing exhausts the stack budget.
pub(crate) fn crossing_error() -> JsError {
    JsError::new(
        wind::error::ErrorKind::RangeError,
        "Maximum call stack size exceeded",
    )
}

/// Lends the live Vm to the parked slot for the duration of a V8 call. The Vm itself stays in
/// place, because it is several kilobytes and calls into V8 are frequent.
pub(crate) struct VmSwap<'a> {
    vm: NonNull<Vm>,
    borrow: PhantomData<&'a mut Vm>,
    shared: SharedRef,
    weight: u32,
}

impl<'a> VmSwap<'a> {
    pub(crate) fn enter(vm: &'a mut Vm, shared: SharedRef) -> Option<Self> {
        let weight = CROSSING_STACK_WEIGHT;
        if !vm.enter_stack_guard_reserved(weight, CROSSING_RESERVE_WEIGHT) {
            return None;
        }
        Some(Self::finish_enter(vm, shared, weight))
    }

    pub(crate) fn enter_unchecked(vm: &'a mut Vm, shared: SharedRef) -> Self {
        let weight = CROSSING_STACK_WEIGHT;
        vm.enter_stack_guard_unchecked(weight);
        Self::finish_enter(vm, shared, weight)
    }

    fn finish_enter(vm: &'a mut Vm, shared: SharedRef, weight: u32) -> Self {
        super::buffers::before_v8_entry(&shared);
        let vm = NonNull::from(vm);
        park(VmSlot::Calling(vm), &shared);
        Self {
            vm,
            borrow: PhantomData,
            shared,
            weight,
        }
    }
}

impl Drop for VmSwap<'_> {
    fn drop(&mut self) {
        drop(take_parked_vm(&self.shared));
        // SAFETY: the slot with the other pointer is gone, so the borrow is exclusive again.
        unsafe { self.vm.as_mut() }.leave_stack_guard(self.weight);
        super::buffers::after_v8_call(&self.shared);
    }
}

/// Runs `run` with the parked Vm, or returns `fallback` when no Vm is parked.
pub(crate) fn with_active_vm<T>(
    shared: &SharedRef,
    fallback: T,
    run: impl FnOnce(&mut Vm) -> T,
) -> T {
    let Some(mut lease) = VmLease::take(shared) else {
        return fallback;
    };
    run(lease.vm())
}
