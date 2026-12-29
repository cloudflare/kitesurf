// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared V8 handle table, interned key table, and parked-VM reentry slots.

use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};

use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsValue;
use wind::error::JsError;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::buffers::{BinaryIntrinsics, BinaryState};
use super::classes::{LANGUAGE_CTORS, V8Classes};
use super::convert::name_to_v8;
use super::ffi_guard;
use super::glue::{self, ObjectIds, PrimordialMap, V8Kind, classify, object_id};
use crate::js::wind_bridge::security::{KEY_INTERN_LIMIT, RealmState, host_key_flags};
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
}

impl Finalizer {
    fn new(shared: Weak<RefCell<Shared>>) -> Option<Self> {
        let callback = Closure::<dyn Fn(JsValue)>::own_aborting(move |held: JsValue| {
            ffi_guard::catch_ffi_value(None, (), || {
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
        });
        let registry = glue::new_finalizer(&callback.into_js_value())?;
        Some(Self { registry })
    }

    fn track(&self, target: &JsValue, id: u32) {
        glue::finalizer_register(&self.registry, target, id);
    }
}

/// Wind realm intrinsics pinned at realm boot so V8 meta/code-gen intrinsics never escape.
#[derive(Default, Clone, Copy)]
pub(crate) struct WindRealmIntrinsics {
    pub language_ctors: [Option<ObjectId>; LANGUAGE_CTORS.len()],
    pub function_ctor: Option<ObjectId>,
    pub eval_fn: Option<ObjectId>,
    pub reflect_obj: Option<ObjectId>,
    pub proxy_ctor: Option<ObjectId>,
    pub proxy_revocable: Option<ObjectId>,
    pub async_fn_ctor: Option<ObjectId>,
    pub async_fn_proto: Option<ObjectId>,
    pub gen_fn_ctor: Option<ObjectId>,
    pub gen_fn_proto: Option<ObjectId>,
    pub async_gen_fn_ctor: Option<ObjectId>,
    pub async_gen_fn_proto: Option<ObjectId>,
}

/// Per-realm V8 bridge state shared by every backend clone and callback in it.
pub(crate) struct Shared {
    /// Per-realm `Math.random()` PRNG, independently seeded from platform CSPRNG.
    pub prng: super::prng::RealmPrng,
    pub global_handle: u32,
    pub(super) entries: Vec<Option<HandleEntry>>,
    pub free: Vec<u32>,
    pub(super) objects: ObjectIds,
    keys: Vec<Rc<str>>,
    /// V8's strings for the first keys. A page can use any number of keys, so this has a limit.
    key_flags: Vec<u8>,
    key_strings: Vec<Option<JsValue>>,
    key_ids: HashMap<Rc<str>, u32>,
    pub wind_objs: HashMap<u32, ObjectId>,
    pub(crate) binary: BinaryState,
    pub proxy_handles: Vec<Option<ProxyEntry>>,
    proxy_free: Vec<u32>,
    pub(super) proxy_by_target: ObjectIds,
    pub(super) proxy_ids: ObjectIds,
    pub proxy_by_value: HashMap<u64, ProxySlot>,
    pub proxy_handler: Option<JsValue>,
    pub read_names: ReadNames,
    finalizer: Option<Finalizer>,
    pub wind_sym_to_v8: HashMap<u32, JsValue>,
    pub(super) v8_sym_to_wind: PrimordialMap,
    pub(super) method_receivers: HashMap<u32, HandleEntry>,
    methods: ObjectIds,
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
    pub v8_math: JsValue,
    pub v8_uint8_ctor: JsValue,
    pub v8_uint8_proto: JsValue,
    pub v8_uri_globals: [JsValue; 6],
    pub wind_intrinsics: WindRealmIntrinsics,
    pub job_callback: JsValue,
    pub v8_classes: Rc<V8Classes>,
    pub v8_errors: Vec<(JsError, JsValue)>,
    #[expect(
        clippy::vec_box,
        reason = "a crossing moves the box, not 1.5 KB of caches"
    )]
    pub spare_caches: Vec<Box<BridgeCaches>>,
    pub state: RealmState,
    pub is_frame: bool,
}

const V8_ERROR_LIMIT: usize = 16;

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
    math: JsValue,
    uint8_ctor: JsValue,
    uint8_proto: JsValue,
    uri_globals: [JsValue; 6],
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
        let prim = glue::primordial_intrinsics();
        let reflect_obj = prim.get(0);
        let proxy_ctor = prim.get(1);
        let proxy_revocable = prim.get(2);
        let async_fn_ctor = prim.get(3);
        let async_fn_proto = prim.get(4);
        let gen_fn_ctor = prim.get(5);
        let gen_fn_proto = prim.get(6);
        let async_gen_fn_ctor = prim.get(7);
        let async_gen_fn_proto = prim.get(8);
        let native_function = prim.get(9);
        let native_eval = prim.get(10);
        let math_prim = prim.get(11);
        let uint8_ctor = prim.get(12);
        let uint8_proto = prim.get(13);
        let uri_globals = [
            prim.get(14),
            prim.get(15),
            prim.get(16),
            prim.get(17),
            prim.get(18),
            prim.get(19),
        ];
        let eval_shim = global_value("eval");
        let (json, math) = (global_value("JSON"), math_prim.clone());
        let fn_native = if native_function.is_function() {
            native_function
        } else {
            function_ctor
        };
        let mut intrinsics = vec![&object_proto, &array_proto, &function_proto, &error_proto];
        intrinsics.extend(&error_protos);
        intrinsics.extend(&error_ctors);
        intrinsics.extend([&fn_native, &object_ctor, &array_ctor, &error_ctor]);
        intrinsics.extend(&array_methods);
        intrinsics.extend([
            &json,
            &math,
            &reflect_obj,
            &proxy_ctor,
            &proxy_revocable,
            &function_shim,
            &async_fn_ctor,
            &async_fn_proto,
            &gen_fn_ctor,
            &gen_fn_proto,
            &async_gen_fn_ctor,
            &async_gen_fn_proto,
            &native_eval,
            &eval_shim,
        ]);
        let classes = Rc::new(V8Classes::capture(&intrinsics));
        Self {
            queue_microtask,
            url_search_params: global_value("URLSearchParams"),
            math: math_prim,
            uint8_ctor,
            uint8_proto,
            uri_globals,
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
    /// Builds the state for a page (`is_frame = false`) or iframe (`is_frame = true`) realm.
    pub(crate) fn new_for_realm(target: JsValue, is_frame: bool) -> SharedRef {
        let shared = Rc::new(RefCell::new(Self::empty(is_frame)));
        let finalizer = Finalizer::new(Rc::downgrade(&shared));
        shared.borrow_mut().finalizer = finalizer;
        let job_callback = Closure::<dyn Fn() -> Result<(), JsValue>>::own_aborting({
            let weak = Rc::downgrade(&shared);
            move || {
                ffi_guard::catch_ffi_result(None, || {
                    run_host_microtask(&weak).map(|()| JsValue::UNDEFINED)
                })
                .map(|_| ())
            }
        });
        shared.borrow_mut().job_callback = job_callback.into_js_value();
        let handle = shared.borrow_mut().intern(&target);
        shared.borrow_mut().global_handle = handle;
        shared
    }

    fn empty(is_frame: bool) -> Self {
        let snap = current_snapshot();
        let prng =
            super::prng::RealmPrng::from_entropy().expect("platform CSPRNG unavailable for PRNG");
        Self {
            prng,
            global_handle: 0,
            entries: vec![None],
            free: Vec::new(),
            objects: ObjectIds::new(),
            keys: Vec::new(),
            key_flags: Vec::new(),
            key_strings: Vec::new(),
            key_ids: HashMap::new(),
            wind_objs: HashMap::new(),
            binary: BinaryState::new(snap.binary),
            proxy_handles: vec![None],
            proxy_free: Vec::new(),
            proxy_by_target: ObjectIds::new(),
            proxy_ids: ObjectIds::new(),
            proxy_by_value: HashMap::new(),
            proxy_handler: None,
            read_names: ReadNames::default(),
            finalizer: None,
            wind_sym_to_v8: HashMap::new(),
            v8_sym_to_wind: super::convert::well_known_symbol_ids(),
            method_receivers: HashMap::new(),
            methods: ObjectIds::new(),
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
            v8_math: snap.math,
            v8_uint8_ctor: snap.uint8_ctor,
            v8_uint8_proto: snap.uint8_proto,
            v8_uri_globals: snap.uri_globals,
            wind_intrinsics: WindRealmIntrinsics::default(),
            job_callback: JsValue::UNDEFINED,
            v8_classes: snap.classes,
            v8_errors: Vec::new(),
            spare_caches: Vec::new(),
            state: RealmState::Active,
            is_frame,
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

    /// Returns the original V8 error object behind a converted engine error. Only for callers
    /// without the thrown value: a Wind error can have the same kind and message.
    pub(crate) fn take_v8_error(&mut self, error: &JsError) -> Option<JsValue> {
        let index = self
            .v8_errors
            .iter()
            .rposition(|(pending, _)| pending == error);
        let value = index.map(|index| self.v8_errors.remove(index).1);
        // Every other recorded error was caught or already crossed back, so it is stale.
        self.v8_errors.clear();
        value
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
            self.objects.set_id(value, raw);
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
        let cached = self.methods.get_value(receiver);
        let pairs = if cached.is_undefined() {
            let pairs = ObjectIds::new();
            self.methods.set_value(receiver, pairs.as_js());
            pairs
        } else {
            ObjectIds::from_raw(cached)
        };
        if let Some(raw) = object_id(&pairs, value) {
            if self.touch_existing(raw) {
                return raw;
            }
        }
        let raw = self.pin(value);
        self.method_receivers
            .insert(raw, HandleEntry::strong(receiver.clone()));
        pairs.set_id(value, raw);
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
                    let cached = self.methods.get_value(&receiver);
                    if !cached.is_undefined() {
                        ObjectIds::from_raw(cached).delete(&value);
                    }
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

    /// Interns property key text up to `KEY_INTERN_LIMIT`; returns `0` past the cap.
    pub(crate) fn intern_key(&mut self, key: &str) -> u32 {
        if let Some(&id) = self.key_ids.get(key) {
            return id;
        }
        if self.keys.len() >= KEY_INTERN_LIMIT {
            return 0;
        }
        let id = self.keys.len() as u32 + 1;
        let text: Rc<str> = Rc::from(key);
        self.keys.push(text.clone());
        self.key_flags.push(host_key_flags(key));
        self.key_ids.insert(text, id);
        id
    }

    // A getter can reenter the bridge and intern another key. Keep the text alive
    // without holding a borrow of Shared or copying its bytes on every access.
    pub(super) fn key_text_and_flags(&self, key_id: u32) -> Option<(Rc<str>, u8)> {
        let index = (key_id as usize).checked_sub(1)?;
        let text = self.keys.get(index)?.clone();
        let flags = self.key_flags.get(index).copied().unwrap_or(0);
        Some((text, flags))
    }

    /// Returns V8's string for a key. V8 finds a property faster by a string that it has seen.
    pub(super) fn key_string(&mut self, key_id: u32) -> Option<JsValue> {
        self.key_string_and_flags(key_id).map(|(string, _)| string)
    }

    /// Returns V8's cached string and precomputed global-filter flags for an interned key.
    pub(super) fn key_string_and_flags(&mut self, key_id: u32) -> Option<(JsValue, u8)> {
        let index = (key_id as usize).checked_sub(1)?;
        let text = self.keys.get(index)?;
        let flags = self.key_flags.get(index).copied().unwrap_or(0);
        if index >= self.key_strings.len() {
            self.key_strings.resize(index + 1, None);
        }
        let string = self.key_strings[index].get_or_insert_with(|| name_to_v8(text));
        Some((string.clone(), flags))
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
        self.proxy_by_target.set_id(target, id);
        self.proxy_ids.set_id(proxy, id);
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

    /// Queues a `vm.host_roots` slot for deferred removal when the VM is not currently parked.
    pub(crate) fn queue_pending_root_drop(&mut self, root: u32) {
        self.pending_proxy_drops.push(root);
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

thread_local! {
    /// Depth of custom element callbacks currently invoked from V8 into the page.
    static REACTION_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(crate) fn enter_reaction() {
    REACTION_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
}

pub(crate) fn leave_reaction() {
    REACTION_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
}

pub(crate) fn in_reaction() -> bool {
    REACTION_DEPTH.with(|depth| depth.get() > 0)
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
                let rt =
                    super::construct_result::wind_error_to_runtime(vm, host, &shared, &error, None);
                let js = super::error::error_to_js(&rt);
                let _ = wind::end_microtask_job(vm, host);
                super::runtime::fire_exception(vm, &shared, js.clone());
                Err(js)
            }
        }
    })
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
}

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

/// Loop iterations allowed per outermost entry before a runaway script is stopped.
const DEFAULT_LOOP_FUEL: u64 = 50_000_000;

/// Owns a Vm borrowed from the parked slot and returns it on drop.
pub(crate) struct VmLease {
    shared: SharedRef,
    vm: Option<VmSlot>,
}

impl VmLease {
    pub(crate) fn take(shared: &SharedRef) -> Option<Self> {
        if !shared
            .try_borrow()
            .is_ok_and(|state| state.state.is_active())
        {
            return None;
        }
        let Some(mut vm) = take_parked_vm(shared) else {
            crate::js::reentry_stats::note_missing_parked_vm();
            return None;
        };
        let prev = crate::js::reentry_stats::enter();
        if prev == 0 {
            // An endless loop would block the thread that the engine Worker needs. The refill
            // also clears an oversized string stop, which is not permanent.
            vm.get_mut().reset_fuel(DEFAULT_LOOP_FUEL);
            // Outermost host entry: no frame or Rust local holds an atom, and timers and
            // events never reach the reclaim in eval.
            let _ = super::modules::reclaim_idle_atoms(vm.get_mut(), 65_536);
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
            crate::js::reentry_stats::leave();
            if std::thread::panicking() {
                if let Ok(mut state) = self.shared.try_borrow_mut() {
                    state.state = RealmState::Poisoned;
                }
                drop(vm);
                return;
            }
            let active = self
                .shared
                .try_borrow()
                .is_ok_and(|state| state.state.is_active());
            if active {
                park(vm, &self.shared);
            }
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
        if !Self::reserve(vm, &shared) {
            return None;
        }
        Some(Self::finish_enter(vm, shared))
    }

    /// Reserves the stack of one crossing. `finish_enter` must follow when this returns true.
    pub(super) fn reserve(vm: &mut Vm, shared: &SharedRef) -> bool {
        let inactive = shared
            .try_borrow()
            .is_ok_and(|state| !state.state.is_active());
        if vm.is_terminated() || inactive {
            return false;
        }
        vm.enter_stack_guard_reserved(CROSSING_STACK_WEIGHT, CROSSING_RESERVE_WEIGHT)
    }

    pub(super) fn finish_enter(vm: &'a mut Vm, shared: SharedRef) -> Self {
        super::buffers::before_v8_entry(&shared);
        let vm = NonNull::from(vm);
        park(VmSlot::Calling(vm), &shared);
        Self {
            vm,
            borrow: PhantomData,
            shared,
            weight: CROSSING_STACK_WEIGHT,
        }
    }
}

impl Drop for VmSwap<'_> {
    fn drop(&mut self) {
        drop(take_parked_vm(&self.shared));
        let realm_poisoned = self
            .shared
            .try_borrow()
            .is_ok_and(|state| state.state == RealmState::Poisoned);
        if std::thread::panicking() || realm_poisoned {
            if let Ok(mut state) = self.shared.try_borrow_mut() {
                state.state = RealmState::Poisoned;
            }
        }
        // SAFETY: the slot with the other pointer is gone, so the borrow is exclusive again.
        let vm = unsafe { self.vm.as_mut() };
        if realm_poisoned {
            vm.poison();
        }
        vm.leave_stack_guard(self.weight);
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
