// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared V8 handle table, interned key table, and parked-VM reentry slots.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use wasm_bindgen::JsValue;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

pub(crate) type SharedRef = Rc<RefCell<Shared>>;

/// One V8 value held behind a Wind host handle.
pub(crate) struct HandleEntry {
    pub value: JsValue,
}

/// One Wind value exposed to V8 through a Proxy.
pub(crate) struct ProxyEntry {
    pub value: Value,
}

/// Per-realm V8 bridge state shared by every backend clone and callback in it.
pub(crate) struct Shared {
    pub _hash_seed: u64,
    pub global_handle: u32,
    pub entries: Vec<Option<HandleEntry>>,
    pub free: Vec<u32>,
    pub objects: js_sys::WeakMap<JsValue, JsValue>,
    pub keys: Vec<String>,
    key_ids: HashMap<String, u32>,
    pub wind_objs: HashMap<u32, ObjectId>,
    pub proxy_handles: Vec<Option<ProxyEntry>>,
    pub proxy_by_target: js_sys::WeakMap<JsValue, JsValue>,
    proxy_ids: js_sys::WeakMap<JsValue, JsValue>,
    pub proxy_by_value: HashMap<u64, JsValue>,
    pub proxy_handler: Option<JsValue>,
    pub v8_symbols: js_sys::Map<JsValue, JsValue>,
    pub v8_object_ctor: JsValue,
    pub v8_array_ctor: JsValue,
    pub v8_function_ctor: JsValue,
    pub v8_error_ctor: JsValue,
    pub v8_object_proto: JsValue,
    pub v8_array_proto: JsValue,
    pub v8_function_proto: JsValue,
    pub v8_error_proto: JsValue,
    pub v8_array_entries: JsValue,
    pub v8_array_keys: JsValue,
    pub v8_array_values: JsValue,
    pub v8_array_for_each: JsValue,
}

#[derive(Clone)]
struct V8IntrinsicSnapshot {
    object_ctor: JsValue,
    array_ctor: JsValue,
    function_ctor: JsValue,
    error_ctor: JsValue,
    object_proto: JsValue,
    array_proto: JsValue,
    function_proto: JsValue,
    error_proto: JsValue,
    array_entries: JsValue,
    array_keys: JsValue,
    array_values: JsValue,
    array_for_each: JsValue,
}

fn global_value(name: &str) -> JsValue {
    let global = js_sys::global();
    js_sys::Reflect::get(&global, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

fn prop_of(obj: &JsValue, name: &str) -> JsValue {
    js_sys::Reflect::get(obj, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

impl V8IntrinsicSnapshot {
    fn capture() -> Self {
        let object_ctor = global_value("Object");
        let array_ctor = global_value("Array");
        let function_shim = global_value("Function");
        let error_ctor = global_value("Error");
        let object_proto = prop_of(&object_ctor, "prototype");
        let array_proto = prop_of(&array_ctor, "prototype");
        let function_proto = prop_of(&function_shim, "prototype");
        let function_ctor = prop_of(&function_proto, "constructor");
        let error_proto = prop_of(&error_ctor, "prototype");
        Self {
            array_entries: prop_of(&array_proto, "entries"),
            array_keys: prop_of(&array_proto, "keys"),
            array_values: prop_of(&array_proto, "values"),
            array_for_each: prop_of(&array_proto, "forEach"),
            object_ctor,
            array_ctor,
            function_ctor,
            error_ctor,
            object_proto,
            array_proto,
            function_proto,
            error_proto,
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
            key_ids: HashMap::new(),
            wind_objs: HashMap::new(),
            proxy_handles: vec![None],
            proxy_by_target: js_sys::WeakMap::new_typed(),
            proxy_ids: js_sys::WeakMap::new_typed(),
            proxy_by_value: HashMap::new(),
            proxy_handler: None,
            v8_symbols: js_sys::Map::new_typed(),
            v8_object_ctor: snap.object_ctor,
            v8_array_ctor: snap.array_ctor,
            v8_function_ctor: snap.function_ctor,
            v8_error_ctor: snap.error_ctor,
            v8_object_proto: snap.object_proto,
            v8_array_proto: snap.array_proto,
            v8_function_proto: snap.function_proto,
            v8_error_proto: snap.error_proto,
            v8_array_entries: snap.array_entries,
            v8_array_keys: snap.array_keys,
            v8_array_values: snap.array_values,
            v8_array_for_each: snap.array_for_each,
        }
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
        let object_like = value.is_object() || value.is_function();
        if object_like {
            let found = self.objects.get(value);
            if let Some(raw) = found.as_f64() {
                let raw = raw as u32;
                if self.entries.get(raw as usize).is_some_and(Option::is_some) {
                    return raw;
                }
            }
        }
        let raw = self.alloc_slot();
        self.entries[raw as usize] = Some(HandleEntry {
            value: value.clone(),
        });
        if object_like {
            self.objects.set(value, &JsValue::from_f64(f64::from(raw)));
        }
        raw
    }

    /// Returns the V8 value for `raw`, if the slot is live.
    pub(crate) fn lookup(&self, raw: u32) -> Option<JsValue> {
        self.entries
            .get(raw as usize)?
            .as_ref()
            .map(|entry| entry.value.clone())
    }

    /// Frees a swept handle slot.
    pub(crate) fn remove(&mut self, raw: u32) {
        let slot = raw as usize;
        if slot == 0 || slot >= self.entries.len() {
            return;
        }
        if let Some(entry) = self.entries[slot].take() {
            if entry.value.is_object() || entry.value.is_function() {
                self.objects.delete(&entry.value);
            }
            self.free.push(raw);
        }
        self.wind_objs.remove(&raw);
    }

    /// Interns property key text and returns its stable bridge id.
    pub(crate) fn intern_key(&mut self, key: &str) -> u32 {
        if let Some(&id) = self.key_ids.get(key) {
            return id;
        }
        let id = self.keys.len() as u32 + 1;
        self.keys.push(key.to_owned());
        self.key_ids.insert(key.to_owned(), id);
        id
    }

    /// Returns the text interned under a bridge key id.
    pub(crate) fn key_text(&self, key_id: u32) -> Option<String> {
        let index = (key_id as usize).checked_sub(1)?;
        self.keys.get(index).cloned()
    }

    /// Registers a Wind value behind a fresh proxy id and returns the id.
    pub(crate) fn add_proxy(&mut self, value: Value, target: &JsValue, proxy: &JsValue) -> u32 {
        BRIDGE_EVER_MINTED.with(|cell| cell.set(true));
        let id = self.proxy_handles.len() as u32;
        self.proxy_handles.push(Some(ProxyEntry { value }));
        let id_js = JsValue::from_f64(f64::from(id));
        self.proxy_by_target.set(target, &id_js);
        self.proxy_ids.set(proxy, &id_js);
        self.proxy_by_value.insert(value.to_bits(), proxy.clone());
        id
    }

    /// Returns the Wind value behind a proxy object minted by this bridge.
    pub(crate) fn proxy_wind_value(&self, value: &JsValue) -> Option<Value> {
        let id = self.proxy_ids.get(value).as_f64()? as u32;
        self.proxy_value(id)
    }

    /// Returns the Wind value stored behind a proxy id.
    pub(crate) fn proxy_value(&self, id: u32) -> Option<Value> {
        self.proxy_handles
            .get(id as usize)?
            .as_ref()
            .map(|entry| entry.value)
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self::empty()
    }
}

struct ParkedVm {
    shared: SharedRef,
    vm: Vm,
}

thread_local! {
    static PARKED_VMS: RefCell<Vec<ParkedVm>> = const { RefCell::new(Vec::new()) };
    static CTX_REENTRY_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static CTX_REENTRY_MAX: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static CTX_UNCHAPERONED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(crate) fn reentry_depth() -> u32 {
    CTX_REENTRY_DEPTH.with(std::cell::Cell::get)
}

pub(crate) fn reentry_stats() -> (u32, u32, u32) {
    let depth = CTX_REENTRY_DEPTH.with(std::cell::Cell::get);
    let max = CTX_REENTRY_MAX.with(std::cell::Cell::get);
    let unchap = CTX_UNCHAPERONED.with(std::cell::Cell::get);
    (depth, max, unchap)
}

const DEFAULT_LOOP_FUEL: u64 = 5_000_000;

/// Makes `vm` available to V8 callbacks for a realm's shared state.
pub(crate) fn return_parked_vm(vm: Vm, shared: &SharedRef) {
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
pub(crate) fn take_parked_vm(shared: &SharedRef) -> Option<Vm> {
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
    vm: Option<Vm>,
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
            vm.fuel = DEFAULT_LOOP_FUEL;
        }
        Some(Self {
            shared: shared.clone(),
            vm: Some(vm),
        })
    }

    pub(crate) fn vm(&mut self) -> &mut Vm {
        self.vm.as_mut().expect("VmLease holds a Vm")
    }

    pub(crate) fn vm_ref(&self) -> &Vm {
        self.vm.as_ref().expect("VmLease holds a Vm")
    }
}

impl Drop for VmLease {
    fn drop(&mut self) {
        if let Some(vm) = self.vm.take() {
            CTX_REENTRY_DEPTH.with(|cell| cell.set(cell.get().saturating_sub(1)));
            return_parked_vm(vm, &self.shared);
        }
    }
}

/// Moves the live Vm into the parked slot for the duration of a V8 call.
pub(crate) struct VmSwap<'a> {
    vm: &'a mut Vm,
    shared: SharedRef,
}

impl<'a> VmSwap<'a> {
    pub(crate) fn enter(vm: &'a mut Vm, shared: SharedRef) -> Self {
        let real = std::mem::replace(vm, Vm::new());
        return_parked_vm(real, &shared);
        Self { vm, shared }
    }
}

impl Drop for VmSwap<'_> {
    fn drop(&mut self) {
        if let Some(real) = take_parked_vm(&self.shared) {
            *self.vm = real;
        }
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
