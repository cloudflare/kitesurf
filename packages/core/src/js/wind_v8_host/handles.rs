// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared V8 handle table, interned key table, and active-VM reentry slot.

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
    pub wind_objs: HashMap<u32, ObjectId>,
    pub proxy_handles: Vec<Option<ProxyEntry>>,
    pub proxy_by_target: js_sys::WeakMap<JsValue, JsValue>,
    pub proxy_by_value: HashMap<u64, JsValue>,
    pub proxy_handler: Option<JsValue>,
    pub v8_symbols: js_sys::Map<JsValue, JsValue>,
}

impl Shared {
    /// Builds the state for a realm whose global fallback is `target`.
    pub(crate) fn new(target: JsValue) -> SharedRef {
        let shared = Rc::new(RefCell::new(Self {
            _hash_seed: super::prng::page_hash_seed(),
            global_handle: 0,
            entries: vec![None],
            free: Vec::new(),
            objects: js_sys::WeakMap::new_typed(),
            keys: Vec::new(),
            wind_objs: HashMap::new(),
            proxy_handles: vec![None],
            proxy_by_target: js_sys::WeakMap::new_typed(),
            proxy_by_value: HashMap::new(),
            proxy_handler: None,
            v8_symbols: js_sys::Map::new_typed(),
        }));
        let handle = shared.borrow_mut().intern(&target);
        shared.borrow_mut().global_handle = handle;
        shared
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

    /// Interns an atom text under a bridge key id.
    pub(crate) fn key_set(&mut self, key_id: u32, key: &str) {
        let index = (key_id as usize).saturating_sub(1);
        if self.keys.len() <= index {
            self.keys.resize(index + 1, String::new());
        }
        self.keys[index] = key.to_owned();
    }

    /// Returns the text interned under a bridge key id.
    pub(crate) fn key_text(&self, key_id: u32) -> Option<String> {
        let index = (key_id as usize).checked_sub(1)?;
        self.keys.get(index).cloned()
    }

    /// Registers a Wind value behind a fresh proxy id and returns the id.
    pub(crate) fn add_proxy(&mut self, value: Value, target: &JsValue) -> u32 {
        let id = self.proxy_handles.len() as u32;
        self.proxy_handles.push(Some(ProxyEntry { value }));
        self.proxy_by_target
            .set(target, &JsValue::from_f64(f64::from(id)));
        self.proxy_by_value.insert(value.to_bits(), target.clone());
        id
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
        Self {
            _hash_seed: super::prng::page_hash_seed(),
            global_handle: 0,
            entries: vec![None],
            free: Vec::new(),
            objects: js_sys::WeakMap::new_typed(),
            keys: Vec::new(),
            wind_objs: HashMap::new(),
            proxy_handles: vec![None],
            proxy_by_target: js_sys::WeakMap::new_typed(),
            proxy_by_value: HashMap::new(),
            proxy_handler: None,
            v8_symbols: js_sys::Map::new_typed(),
        }
    }
}

thread_local! {
    static ACTIVE_VM: RefCell<Option<Vm>> = const { RefCell::new(None) };
}

/// Parks `vm` in the thread-local slot so V8 callbacks can reenter it.
pub(crate) fn park_vm(vm: Vm) -> bool {
    ACTIVE_VM.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return false;
        }
        *slot = Some(vm);
        true
    })
}

/// Removes the parked Vm, if any.
pub(crate) fn take_active_vm() -> Option<Vm> {
    ACTIVE_VM.with(|slot| slot.borrow_mut().take())
}

/// Restores a Vm previously taken with `take_active_vm`.
pub(crate) fn return_active_vm(vm: Vm) {
    ACTIVE_VM.with(|slot| *slot.borrow_mut() = Some(vm));
}

/// Moves the live Vm into the active slot for the duration of a V8 call.
pub(crate) struct VmSwap<'a> {
    vm: &'a mut Vm,
}

impl<'a> VmSwap<'a> {
    pub(crate) fn enter(vm: &'a mut Vm) -> Self {
        let real = std::mem::replace(vm, Vm::new());
        ACTIVE_VM.with(|slot| {
            let mut slot = slot.borrow_mut();
            debug_assert!(slot.is_none(), "active Vm nested without a take");
            *slot = Some(real);
        });
        Self { vm }
    }
}

impl Drop for VmSwap<'_> {
    fn drop(&mut self) {
        if let Some(real) = take_active_vm() {
            *self.vm = real;
        }
    }
}

/// Runs `run` with the parked Vm, or returns `fallback` when no Vm is parked.
pub(crate) fn with_active_vm<T>(fallback: T, run: impl FnOnce(&mut Vm) -> T) -> T {
    let Some(mut vm) = take_active_vm() else {
        return fallback;
    };
    let result = run(&mut vm);
    return_active_vm(vm);
    result
}
