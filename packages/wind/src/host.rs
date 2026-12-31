// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host seam traits implemented by embedders and the Kitesurf V8 bridge.

use core::sync::atomic::{AtomicU64, Ordering};
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::promise::Job;
use crate::error::{ErrorKind, JsError};
use crate::hash::{seed, splitmix64};
use crate::value::{ObjectId, Value};

const TWO_POW_53: f64 = 9_007_199_254_740_992.0;
const FALLBACK_GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;
static FALLBACK_PRNG_STATE: AtomicU64 = AtomicU64::new(0);

#[cold]
#[inline(never)]
fn init_fallback_prng() {
    let raw = splitmix64(seed() ^ FALLBACK_GAMMA);
    let non_zero = if raw == 0 { FALLBACK_GAMMA } else { raw };
    let _ = FALLBACK_PRNG_STATE.compare_exchange(0, non_zero, Ordering::AcqRel, Ordering::Acquire);
}

fn next_prng_word() -> u64 {
    if FALLBACK_PRNG_STATE.load(Ordering::Relaxed) == 0 {
        init_fallback_prng();
    }
    splitmix64(FALLBACK_PRNG_STATE.fetch_add(FALLBACK_GAMMA, Ordering::Relaxed))
}

fn word_to_f64(word: u64) -> f64 {
    ((word >> 11) as f64) / TWO_POW_53
}

/// Per-instance lock-free PRNG fallback used when a host does not supply its own PRNG.
fn next_default_random_f64() -> f64 {
    word_to_f64(next_prng_word())
}

/// What a host method call did.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MethodCall {
    Returned(Value),
    /// The property holds this value, which is not a function. The VM throws the error, because
    /// it knows the expression to name.
    NotCallable(Value),
}

/// Opaque handle to an embedder-owned native object or function.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct HostHandle(pub u32);

impl HostHandle {
    /// Builds a handle from its raw embedder index.
    #[inline(always)]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw embedder index.
    #[inline(always)]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

const _: () = assert!(core::mem::size_of::<HostHandle>() == 4);

/// Partial ECMAScript property descriptor crossing the host boundary.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct PropDesc {
    /// Data property value.
    pub value: Option<Value>,
    /// Accessor getter.
    pub get: Option<Value>,
    /// Accessor setter.
    pub set: Option<Value>,
    /// Writable attribute for data properties.
    pub writable: Option<bool>,
    /// Enumerable attribute.
    pub enumerable: Option<bool>,
    /// Configurable attribute.
    pub configurable: Option<bool>,
}

impl PropDesc {
    /// Builds a data property descriptor with all attributes specified.
    pub fn data(value: Value, writable: bool, enumerable: bool, configurable: bool) -> Self {
        Self {
            value: Some(value),
            get: None,
            set: None,
            writable: Some(writable),
            enumerable: Some(enumerable),
            configurable: Some(configurable),
        }
    }

    /// Builds an accessor property descriptor with all attributes specified.
    pub fn accessor(get: Value, set: Value, enumerable: bool, configurable: bool) -> Self {
        Self {
            value: None,
            get: Some(get),
            set: Some(set),
            writable: None,
            enumerable: Some(enumerable),
            configurable: Some(configurable),
        }
    }

    /// Returns `true` when the descriptor supplies an accessor field.
    #[inline]
    pub const fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    /// Returns `true` when the descriptor supplies a data value.
    #[inline]
    pub const fn is_data(&self) -> bool {
        self.value.is_some()
    }
}

/// View metadata for a host-backed ArrayBuffer element or method operation.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BufferViewSpec {
    /// TypedArray kind code 0..11, or `u8::MAX` for DataView.
    pub kind: u8,
    /// Byte offset from the start of the buffer.
    pub byte_offset: u32,
    /// Element count for TypedArray, or byte length for DataView.
    pub length: u32,
    /// Wind object id of the view, for V8 wrapper identity.
    pub wind_id: u32,
    /// Whether the view tracks the buffer length when it resizes.
    pub tracking: bool,
}

/// Promise rejection tracking operation reported to the host.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RejectionOp {
    /// A promise was rejected without a handler yet.
    Reject,
    /// A handler was attached to a rejected promise.
    Handle,
}

fn unsupported_host_op() -> JsError {
    JsError::new(ErrorKind::TypeError, "host operation is not supported")
}

/// Embedder hooks for native objects, promises, clocks, and modules.
/// `V` is the VM context type; standalone tests use the default `()`.
pub trait HostHooks<V = ()> {
    /// Reads a named property from a native host object.
    fn host_get_prop(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
    ) -> Result<Value, JsError> {
        Err(unsupported_host_op())
    }

    /// Writes a named property on a native host object.
    fn host_set_prop(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
        _val: Value,
    ) -> Result<bool, JsError> {
        Err(unsupported_host_op())
    }

    /// Reads an indexed element from a native host object.
    fn host_get_elem(&mut self, _vm: &mut V, _h: HostHandle, _idx: u32) -> Result<Value, JsError> {
        Err(unsupported_host_op())
    }

    /// Writes an indexed element on a native host object.
    fn host_set_elem(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _idx: u32,
        _val: Value,
    ) -> Result<bool, JsError> {
        Err(unsupported_host_op())
    }

    /// Calls a native host function.
    fn host_call(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Err(unsupported_host_op())
    }

    /// Calls a native host method in one crossing; `None` falls back to get+call.
    fn host_call_method(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
        _args: &[Value],
    ) -> Option<Result<MethodCall, JsError>> {
        None
    }

    /// Calls the embedder's own `class.prototype[key]`, or its getter, on one of its objects.
    /// `None` means the embedder has no such builtin, so the caller reports a bad receiver.
    fn host_call_builtin(
        &mut self,
        _vm: &mut V,
        _class: &str,
        _key: &str,
        _this: Value,
        _args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        None
    }

    /// Evaluates `lhs instanceof host_ctor`; `None` falls back to prototype walk.
    fn host_instanceof(
        &mut self,
        _vm: &mut V,
        _lhs: Value,
        _h: HostHandle,
    ) -> Option<Result<bool, JsError>> {
        None
    }

    /// Constructs a native host constructor.
    fn host_construct(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _new_target: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Err(unsupported_host_op())
    }

    /// Reads a property with a runtime-computed key.
    fn host_get_prop_dynamic(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _recv: Value,
        _key: Value,
    ) -> Result<Value, JsError> {
        Err(unsupported_host_op())
    }

    /// Tests property presence on a native host object.
    fn host_has_prop(&mut self, _vm: &mut V, _h: HostHandle, _key: Value) -> Result<bool, JsError> {
        Err(unsupported_host_op())
    }

    /// Deletes a property from a native host object.
    fn host_delete_prop(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _key: Value,
    ) -> Result<bool, JsError> {
        Err(unsupported_host_op())
    }

    /// Enumerates own keys of a native host object.
    fn host_own_keys(&mut self, _vm: &mut V, _h: HostHandle) -> Result<Vec<Value>, JsError> {
        Err(unsupported_host_op())
    }

    /// Reads an own property descriptor from a native host object.
    fn host_get_own_prop_desc(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        Err(unsupported_host_op())
    }

    /// Defines an own property on a native host object.
    fn host_define_own_prop(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _key: Value,
        _desc: PropDesc,
    ) -> Result<bool, JsError> {
        Err(unsupported_host_op())
    }

    /// Returns the [[Prototype]] of a native host object.
    fn host_get_proto(&mut self, _vm: &mut V, _h: HostHandle) -> Result<Option<ObjectId>, JsError> {
        Err(unsupported_host_op())
    }

    /// Sets the [[Prototype]] of a native host object.
    fn host_set_proto(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _proto: Option<ObjectId>,
    ) -> Result<bool, JsError> {
        Err(unsupported_host_op())
    }

    /// Reports whether a native host object is extensible.
    fn host_is_extensible(&mut self, _vm: &mut V, _h: HostHandle) -> Result<bool, JsError> {
        Err(unsupported_host_op())
    }

    /// Reports whether a native host object is an Array (for `Array.isArray` and `JSON.stringify`).
    fn host_is_array(&mut self, _vm: &mut V, _h: HostHandle) -> Result<bool, JsError> {
        Ok(false)
    }

    /// Reports whether a native host function is the `Array` of another realm. `map` and the
    /// other methods that ask for `Symbol.species` then create an array of their own realm.
    fn host_is_array_constructor(&mut self, _vm: &mut V, _h: HostHandle) -> bool {
        false
    }

    /// Runs before each collection, while every host object that is about to be freed still exists.
    fn before_gc(&mut self, _vm: &mut V) {}

    /// Returns the live byte length and detached state of an external ArrayBuffer.
    fn host_buffer_len(&mut self, _vm: &mut V, _h: HostHandle) -> Option<(u32, bool)> {
        None
    }

    /// Returns the live `(length, byteOffset)` of an external TypedArray or DataView.
    fn host_view_len(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _is_data_view: bool,
    ) -> Option<(u32, u32)> {
        None
    }

    /// Reads bytes from an external ArrayBuffer.
    fn host_buffer_read(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _offset: u32,
        _out: &mut [u8],
    ) -> bool {
        false
    }

    /// Writes bytes to an external ArrayBuffer.
    fn host_buffer_write(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _offset: u32,
        _src: &[u8],
    ) -> bool {
        false
    }

    /// Runs a V8 ArrayBuffer, TypedArray, or DataView method on an external buffer.
    fn host_buffer_op(
        &mut self,
        _vm: &mut V,
        _h: HostHandle,
        _view: Option<BufferViewSpec>,
        _method: &str,
        _args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        None
    }

    /// Notifies the host that a native host object was swept by the GC.
    fn on_host_object_swept(&mut self, _h: HostHandle) {}

    /// Notifies the host that a Wind external buffer or view was swept by the GC.
    fn on_external_object_swept(&mut self, _h: HostHandle) {}

    /// Reports whether this host is a stand-in rather than an embedder host.
    /// Debug checks reject automatic collections with a stand-in under a real host.
    #[cfg(any(test, debug_assertions))]
    #[doc(hidden)]
    fn is_stand_in(&self) -> bool {
        false
    }

    /// Notifies the host of a promise rejection state change.
    fn on_promise_rejection(&mut self, _vm: &mut V, _promise: ObjectId, _op: RejectionOp) {}

    /// Returns the current wall clock in milliseconds since the Unix epoch.
    fn now_ms(&self) -> f64 {
        0.0
    }

    /// Returns the local timezone offset in milliseconds for `utc_ms`.
    fn local_tz_offset_ms(&self, _utc_ms: f64) -> i32 {
        0
    }

    /// Returns a random `f64` in `[0, 1)`.
    fn random_f64(&mut self) -> f64 {
        next_default_random_f64()
    }

    /// Writes one formatted line from `console.*` or global `print`.
    /// Defaults to no output on wasm32 and stdout on generic hosts.
    fn console_write(&mut self, line: &str) {
        crate::platform::console_write_default(line);
    }
    /// Whether `queue_microtask` may accept jobs. Hosts that always return `None`
    /// can return `false` so microtask draining skips the virtual call per enqueue.
    fn queues_microtasks(&self) -> bool {
        true
    }

    /// Schedules a microtask on the embedder's queue. `None` keeps the VM queue.
    fn queue_microtask(&mut self, _vm: &mut V, _job: Job) -> Option<()> {
        None
    }

    /// Resolves a module specifier to a canonical key.
    fn resolve_module(
        &mut self,
        _spec: &str,
        _referrer: Option<&str>,
        _mod_type: Option<&str>,
    ) -> Result<String, String> {
        Err("module resolution is not available".to_owned())
    }

    /// Starts a dynamic `import()` and returns the module namespace promise object.
    fn host_import_dynamic(
        &mut self,
        _vm: &mut V,
        _spec: Value,
        _referrer: Option<&str>,
        _opts: Value,
    ) -> Result<ObjectId, JsError> {
        Err(unsupported_host_op())
    }
}

/// Default host implementation where every operation is unsupported and clocks are zero.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopHostHooks;

impl HostHooks<()> for NoopHostHooks {
    fn queues_microtasks(&self) -> bool {
        false
    }

    #[cfg(any(test, debug_assertions))]
    fn is_stand_in(&self) -> bool {
        true
    }
}

/// Standalone host with an isolated SplitMix64 PRNG seeded from the instance seed.
#[derive(Clone, Debug)]
pub struct SeededHost {
    state: u64,
}

impl SeededHost {
    /// Creates a standalone host seeded from the instance seed stream.
    pub fn new() -> Self {
        Self::with_seed(next_prng_word())
    }

    /// Creates a deterministic standalone host from `seed` for reproducible tests.
    pub const fn with_seed(seed: u64) -> Self {
        Self {
            state: splitmix64(seed),
        }
    }
}

impl Default for SeededHost {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> HostHooks<V> for SeededHost {
    fn queues_microtasks(&self) -> bool {
        false
    }

    fn random_f64(&mut self) -> f64 {
        self.state = self.state.wrapping_add(FALLBACK_GAMMA);
        word_to_f64(splitmix64(self.state))
    }

    #[cfg(any(test, debug_assertions))]
    fn is_stand_in(&self) -> bool {
        true
    }
}

#[cfg(any(test, debug_assertions))]
crate::platform::wind_local! {
    static ACTIVE_REAL_HOST: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// Restores the enclosing host-kind marker when a VM entry scope exits.
/// Compiled only in tests and debug builds so release Wasm pays zero cost.
#[cfg(any(test, debug_assertions))]
pub(crate) struct HostScopeGuard {
    saved: bool,
}

#[cfg(any(test, debug_assertions))]
impl Drop for HostScopeGuard {
    fn drop(&mut self) {
        ACTIVE_REAL_HOST.with(|cell| cell.set(self.saved));
    }
}

/// Tracks whether a real embedder host is active on the current execution path.
/// Top-level standalone entries reset the marker so sibling VMs may use `DefaultHost`.
#[cfg(any(test, debug_assertions))]
pub(crate) fn enter_host_scope(
    reset_on_stand_in: bool,
    host: &dyn HostHooks<crate::vm::Vm>,
) -> HostScopeGuard {
    let saved = ACTIVE_REAL_HOST.with(core::cell::Cell::get);
    if !host.is_stand_in() {
        ACTIVE_REAL_HOST.with(|cell| cell.set(true));
    } else if reset_on_stand_in {
        ACTIVE_REAL_HOST.with(|cell| cell.set(false));
    }
    HostScopeGuard { saved }
}

/// Verifies that an automatic collection does not use a stand-in under a real host.
/// Explicit embedder collections stay exempt so test hooks may collect directly.
#[cfg(any(test, debug_assertions))]
pub(crate) fn assert_automatic_gc_host(host: &dyn HostHooks<crate::vm::Vm>) {
    debug_assert!(
        !(ACTIVE_REAL_HOST.with(core::cell::Cell::get) && host.is_stand_in()),
        "automatic garbage collection ran with a stand-in host while a real host is active",
    );
}

/// External store for swapped-out bytecode chunks and source text.
pub trait CodeStore {
    /// Minimum payload size in bytes eligible for swapping.
    fn min_bytes(&self) -> usize;
    /// Stores `bytes` and returns a stable key, or `None` when the store is full.
    fn put(&self, bytes: &[u8]) -> Option<u32>;
    /// Reads `len` bytes at `offset` for `key` into `out`.
    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool;
    /// Releases the stored entry for `key` of `len` bytes.
    fn release(&self, key: u32, len: usize);
    /// Flushes pending writes to durable storage.
    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::StringId;

    #[test]
    fn prop_desc_builders_distinguish_data_and_accessor() {
        let data = PropDesc::data(Value::from_i32(3), true, false, true);
        assert!(data.is_data());
        assert!(!data.is_accessor());
        assert_eq!(data.value, Some(Value::from_i32(3)));
        assert_eq!(data.writable, Some(true));
        assert_eq!(data.enumerable, Some(false));
        let accessor = PropDesc::accessor(Value::UNDEFINED, Value::NULL, true, false);
        assert!(accessor.is_accessor());
        assert!(!accessor.is_data());
        assert_eq!(accessor.get, Some(Value::UNDEFINED));
        assert_eq!(accessor.configurable, Some(false));
        let empty = PropDesc::default();
        assert!(!empty.is_data());
        assert!(!empty.is_accessor());
    }

    #[test]
    fn noop_hooks_report_unsupported_operations_and_zero_clock() {
        let mut hooks = NoopHostHooks;
        let mut vm = ();
        let handle = HostHandle::new(5);
        let err = hooks
            .host_get_prop(&mut vm, handle, Value::UNDEFINED, Atom(1))
            .expect_err("noop hooks reject host reads");
        assert_eq!(err.kind, ErrorKind::TypeError);
        assert_eq!(hooks.now_ms(), 0.0);
        assert_eq!(hooks.local_tz_offset_ms(12.0), 0);
        let first = hooks.random_f64();
        let second = hooks.random_f64();
        assert!((0.0..1.0).contains(&first));
        assert!((0.0..1.0).contains(&second));
        assert_ne!(first, second);
        hooks.on_host_object_swept(handle);
        hooks.on_promise_rejection(
            &mut vm,
            ObjectId::from_raw(1).expect("1 is nonzero"),
            RejectionOp::Reject,
        );
    }

    #[test]
    fn host_handles_and_rejection_ops_roundtrip() {
        let handle = HostHandle::new(17);
        assert_eq!(handle.raw(), 17);
        assert_eq!(handle, HostHandle(17));
        assert_ne!(RejectionOp::Reject, RejectionOp::Handle);
        let string = Value::from_string(StringId(3));
        assert_eq!(string.as_string(), Some(StringId(3)));
    }

    #[test]
    fn seeded_host_uses_per_instance_prng_and_supports_deterministic_seeds() {
        let mut host_a = SeededHost::new();
        let mut host_b = SeededHost::new();
        let seq_a: Vec<f64> = (0..8)
            .map(|_| HostHooks::<()>::random_f64(&mut host_a))
            .collect();
        let seq_b: Vec<f64> = (0..8)
            .map(|_| HostHooks::<()>::random_f64(&mut host_b))
            .collect();
        for &val in seq_a.iter().chain(&seq_b) {
            assert!(val.is_finite() && (0.0..1.0).contains(&val));
        }
        assert_ne!(seq_a, seq_b);

        let mut det_a = SeededHost::with_seed(0x1234_5678);
        let mut det_b = SeededHost::with_seed(0x1234_5678);
        let mut det_c = SeededHost::with_seed(0x8765_4321);
        for _ in 0..8 {
            let a = HostHooks::<()>::random_f64(&mut det_a);
            let b = HostHooks::<()>::random_f64(&mut det_b);
            let c = HostHooks::<()>::random_f64(&mut det_c);
            assert_eq!(a, b);
            assert_ne!(a, c);
        }

        let mut zero_host = SeededHost::with_seed(0);
        let first = HostHooks::<()>::random_f64(&mut zero_host);
        let second = HostHooks::<()>::random_f64(&mut zero_host);
        assert!((0.0..1.0).contains(&first));
        assert_ne!(first, second);
    }
}
