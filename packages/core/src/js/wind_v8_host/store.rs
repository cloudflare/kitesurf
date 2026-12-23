// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The V8 page store: JS callbacks that keep swapped Wind chunks out of wasm memory.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use js_sys::Function;
use wasm_bindgen::{JsCast, JsValue};
use wind::host::CodeStore as SwapStore;

pub(crate) struct StoreBridge {
    min_bytes: Cell<usize>,
    callbacks: RefCell<Option<crate::js::wind_runtime::CodeStoreCallbacks>>,
    pub(crate) reads: Cell<u64>,
    pub(crate) failures: Cell<u64>,
    pub(crate) flushes: Cell<u64>,
}

thread_local! {
    static BRIDGE: Rc<StoreBridge> = Rc::new(StoreBridge::default());
}

/// The store of this isolate.
pub(crate) fn bridge() -> Rc<StoreBridge> {
    BRIDGE.with(Rc::clone)
}

/// What a Wind VM keeps: a handle that finds the isolate's store, which holds JS functions and
/// so cannot be shared itself.
pub(crate) struct IsolateStore;

impl SwapStore for IsolateStore {
    fn min_bytes(&self) -> usize {
        bridge().min_bytes()
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        bridge().put(bytes)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        bridge().read(key, offset, len, out)
    }

    fn release(&self, key: u32, len: usize) {
        bridge().release(key, len);
    }

    fn flush(&self) {
        SwapStore::flush(bridge().as_ref());
    }
}

impl Default for StoreBridge {
    fn default() -> Self {
        Self {
            min_bytes: Cell::new(0),
            callbacks: RefCell::new(None),
            reads: Cell::new(0),
            failures: Cell::new(0),
            flushes: Cell::new(0),
        }
    }
}

impl StoreBridge {
    pub(crate) fn set(
        &self,
        min_bytes: usize,
        callbacks: Option<crate::js::wind_runtime::CodeStoreCallbacks>,
    ) {
        self.min_bytes.set(min_bytes);
        *self.callbacks.borrow_mut() = callbacks;
        self.reads.set(0);
        self.failures.set(0);
        self.flushes.set(0);
    }

    pub(crate) fn installed(&self) -> bool {
        self.callbacks.borrow().is_some()
    }

    fn take_callbacks(&self) -> Option<crate::js::wind_runtime::CodeStoreCallbacks> {
        self.callbacks.borrow_mut().take()
    }
}

struct CallbackGuard<'a> {
    bridge: &'a StoreBridge,
    callbacks: Option<crate::js::wind_runtime::CodeStoreCallbacks>,
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        let Some(callbacks) = self.callbacks.take() else {
            return;
        };
        if let Ok(mut slot) = self.bridge.callbacks.try_borrow_mut() {
            if slot.is_none() {
                *slot = Some(callbacks);
            }
        }
    }
}

impl SwapStore for StoreBridge {
    fn min_bytes(&self) -> usize {
        self.min_bytes.get()
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let callbacks = self.take_callbacks()?;
        let mut guard = CallbackGuard {
            bridge: self,
            callbacks: Some(callbacks),
        };
        let callbacks = guard.callbacks.as_mut()?;
        (callbacks.put)(bytes)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let Some(callbacks) = self.take_callbacks() else {
            return false;
        };
        let mut guard = CallbackGuard {
            bridge: self,
            callbacks: Some(callbacks),
        };
        let callbacks = guard.callbacks.as_mut().expect("callbacks are present");
        self.reads.set(self.reads.get() + 1);
        out.clear();
        let ok = (callbacks.read)(key, offset, len, out) && out.len() == len;
        if !ok {
            self.failures.set(self.failures.get() + 1);
        }
        ok
    }

    fn release(&self, key: u32, len: usize) {
        let Some(callbacks) = self.take_callbacks() else {
            return;
        };
        let mut guard = CallbackGuard {
            bridge: self,
            callbacks: Some(callbacks),
        };
        let callbacks = guard.callbacks.as_mut().expect("callbacks are present");
        (callbacks.release)(key, len);
    }

    fn flush(&self) {
        let Some(callbacks) = self.take_callbacks() else {
            return;
        };
        let mut guard = CallbackGuard {
            bridge: self,
            callbacks: Some(callbacks),
        };
        let callbacks = guard.callbacks.as_mut().expect("callbacks are present");
        self.flushes.set(self.flushes.get() + 1);
        (callbacks.flush)();
    }
}

pub(crate) fn js_code_store_callbacks(
    put: Function,
    read: Function,
    release: Function,
    flush: Function,
) -> crate::js::wind_runtime::CodeStoreCallbacks {
    crate::js::wind_runtime::CodeStoreCallbacks {
        put: Box::new(move |bytes: &[u8]| {
            let view = js_sys::Uint8Array::from(bytes);
            let key = put.call1(&JsValue::UNDEFINED, &view).ok()?.as_f64()?;
            if !key.is_finite() || key < 0.0 || key > f64::from(u32::MAX) {
                return None;
            }
            Some(key as u32)
        }),
        read: Box::new(
            move |key: u32, offset: usize, len: usize, out: &mut Vec<u8>| {
                let Ok(value) = read.call3(
                    &JsValue::UNDEFINED,
                    &JsValue::from_f64(f64::from(key)),
                    &JsValue::from_f64(offset as f64),
                    &JsValue::from_f64(len as f64),
                ) else {
                    return false;
                };
                let Ok(bytes) = value.dyn_into::<js_sys::Uint8Array>() else {
                    return false;
                };
                out.extend_from_slice(&bytes.to_vec());
                true
            },
        ),
        release: Box::new(move |key: u32, len: usize| {
            let _ = release.call2(
                &JsValue::UNDEFINED,
                &JsValue::from_f64(f64::from(key)),
                &JsValue::from_f64(len as f64),
            );
        }),
        flush: Box::new(move || {
            let _ = flush.call0(&JsValue::UNDEFINED);
        }),
    }
}
