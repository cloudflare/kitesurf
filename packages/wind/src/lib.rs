// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kitesurf-native pure-Rust ECMAScript engine.

#![no_std]
#![feature(optimize_attribute)]
#![cfg_attr(target_arch = "wasm32", feature(core_float_math))]
#![cfg_attr(target_arch = "x86_64", feature(hint_prefetch, portable_simd))]
#![deny(unsafe_code)]

extern crate alloc;
#[cfg(any(test, not(target_arch = "wasm32")))]
extern crate std;
#[cfg(not(target_arch = "wasm32"))]
#[allow(
    unsafe_code,
    reason = "native small-block chunk slab GlobalAlloc backed by System"
)]
mod native_alloc;
#[cfg(not(target_arch = "wasm32"))]
pub use native_alloc::SmallAlloc;

pub mod atom;
pub(crate) mod bigint;
pub(crate) mod branchless;
#[cfg(test)]
mod browser_parity_tests;
pub mod builtins;
pub mod compiler;
mod cold_sort;
pub mod cold_codec;
pub mod cold_store;
pub mod collections;
#[cfg(test)]
mod counters;
pub mod error;
pub mod gc;
pub(crate) mod hash;
pub mod heap;
pub mod host;
pub mod host_abi;
pub mod module;
pub mod names;
pub(crate) mod nesting;
pub mod parser;
pub(crate) mod platform;
pub mod realm;
pub mod shape;
mod small_map;
pub mod string;
mod tuning;
pub mod value;
pub mod vm;

use alloc::string::{String, ToString};

use crate::builtins::number_ops::number_to_string;
use crate::realm::RealmSnapshot;
use crate::vm::Vm;

pub use crate::realm::{Intrinsics, Realm, RealmOptions, RealmSnapshot as Snapshot};

/// Default embedder hooks for standalone execution.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultHost;

impl HostHooks<Vm> for DefaultHost {
    fn queues_microtasks(&self) -> bool {
        false
    }
}

/// A result waiting for its caller must survive collections during the checkpoint.
/// Cleanup callbacks run after the last microtask and may enqueue more of their own.
pub fn finish_job(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
    limit: usize,
) -> Result<usize, JsError> {
    vm.with_root(result, |vm| {
        let steps = builtins::promise::drain_microtasks(vm, host, limit)?;
        if steps >= limit || !vm.no_call_active() {
            return Ok(steps);
        }
        vm.end_job();
        if vm.heap.pending_finalizations.is_empty() {
            return Ok(steps);
        }
        builtins::collections::run_finalization_cleanup_jobs(vm, host)?;
        let steps = steps + builtins::promise::drain_microtasks(vm, host, limit - steps)?;
        if steps < limit {
            vm.end_job();
        }
        Ok(steps)
    })
}

/// Ends one microtask job: expires per-job roots and runs queued cleanup jobs.
pub fn end_microtask_job(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    vm.end_job();
    if vm.heap.pending_finalizations.is_empty() {
        return Ok(());
    }
    builtins::collections::run_finalization_cleanup_jobs(vm, host).map(|_| ())
}

/// Keeps a field's drop glue out of line via `#[inline(never)]`. Field access and disjoint
/// borrows still work through `Deref` and `DerefMut`.
#[repr(transparent)]
pub struct Cold<T>(core::mem::ManuallyDrop<T>);

impl<T> Cold<T> {
    const fn new(value: T) -> Self {
        Self(core::mem::ManuallyDrop::new(value))
    }
}

impl<T> core::ops::Deref for Cold<T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> core::ops::DerefMut for Cold<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T> Drop for Cold<T> {
    #[inline(never)]
    #[allow(unsafe_code, reason = "drops private ManuallyDrop value out of line")]
    fn drop(&mut self) {
        // SAFETY: `self.0` is a private `ManuallyDrop` field dropped only here in `Drop::drop`,
        // and no code reads or drops `self.0` after this call.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.0) };
    }
}

/// Script evaluation engine backed by one realm.
pub struct Engine {
    realm: Cold<Realm>,
    host: Cold<crate::host::SeededHost>,
}

impl Engine {
    /// Creates an engine from the shared prebuilt realm snapshot.
    pub fn new() -> Result<Self, JsError> {
        Self::with_options(crate::realm::RealmOptions::default())
    }
    pub fn with_options(options: crate::realm::RealmOptions) -> Result<Self, JsError> {
        Ok(Self {
            realm: Cold::new(Realm::with_options(options)?),
            host: Cold::new(crate::host::SeededHost::new()),
        })
    }

    /// Creates an engine by cloning a realm snapshot.
    pub fn from_snapshot(snapshot: &RealmSnapshot) -> Self {
        Self {
            realm: Cold::new(snapshot.instantiate()),
            host: Cold::new(crate::host::SeededHost::new()),
        }
    }

    /// Evaluates `src` and returns its completion value.
    pub fn eval_value(&mut self, src: &str) -> Result<Value, JsError> {
        let Realm { vm, .. } = &mut *self.realm;
        let value = vm.eval_source(src, &mut *self.host)?;
        Ok(value)
    }

    /// Evaluates `src` and formats its completion value with ECMAScript `ToString`.
    pub fn eval_script(&mut self, src: &str) -> Result<String, JsError> {
        let value = self.eval_value(src)?;
        finish_job(&mut self.realm.vm, &mut *self.host, value, usize::MAX)?;
        if let Some(int) = value.as_i32() {
            return Ok(int.to_string());
        }
        if value.is_f64() {
            return Ok(number_to_string(value.as_f64_unchecked(), 10));
        }
        let vm = &mut self.realm.vm;
        let text = crate::vm::ops::to_string_value_with_host(vm, &mut *self.host, value)?;
        let Some(id) = text.as_string() else {
            return Err(JsError::new(
                crate::error::ErrorKind::TypeError,
                "result is not a string",
            ));
        };
        Ok(self.realm.vm.heap.strings.to_rust_string_lossy(id))
    }

    /// Returns the underlying realm.
    pub fn realm(&self) -> &Realm {
        &self.realm
    }

    /// Returns the underlying realm mutably.
    pub fn realm_mut(&mut self) -> &mut Realm {
        &mut self.realm
    }
}

/// Evaluates `src` in a fresh realm cloned from the shared snapshot.
pub fn eval_fresh(src: &str) -> Result<String, JsError> {
    eval_fresh_with_options(src, crate::realm::RealmOptions::default())
}

/// Evaluates `src` in a fresh realm with the given options.
pub fn eval_fresh_with_options(
    src: &str,
    options: crate::realm::RealmOptions,
) -> Result<String, JsError> {
    let mut engine = Engine::with_options(options)?;
    engine.eval_script(src)
}

pub(crate) use small_map::SmallMap;
pub use atom::{Atom, AtomTable};
pub use error::{ErrorKind, JsError, Span};
pub use gc::{collect, GcStats, GrayGraphSnapshot, RootScope, RootStack};
pub use hash::set_seed_source;
pub use heap::{
    Arena, ElementsArena, ElementsKind, Heap, ObjHeader, ObjectKind, SlabClass, SparseElements,
};
pub use host::{CodeStore, HostHandle, HostHooks, NoopHostHooks, PropDesc, RejectionOp};
pub use shape::{DictEntry, DictObject, PropSlot, PropertyFlags, Shape, ShapeTable};
pub use string::{JsStringData, StringArena};
pub use value::{
    BigIntId, ChunkId, DictId, ElementsId, ObjectId, OverflowId, ShapeId, StringId, SymbolId,
    UpvalId, Value,
};

#[cfg(test)]
mod miri_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weak_ref_targets_live_through_the_checkpoint_not_forever() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_value(
                "var ref = new WeakRef({ x: 7 }); var seen; \
                 queueMicrotask(() => { seen = ref.deref().x; });",
            )
            .expect("setup");
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        engine.eval_script("0").expect("checkpoint");
        assert_eq!(engine.eval_script("seen").expect("microtask"), "7");
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        let value = engine.eval_script("ref.deref()").expect("deref");
        assert_eq!(value, "undefined");
    }

    #[test]
    fn keep_during_job_clears_at_the_job_boundary() {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let value = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
        vm.heap.keep_alive_until_job_end(value);
        finish_job(vm, &mut DefaultHost, Value::UNDEFINED, 64).expect("finish job");
        assert!(vm.heap.keep_during_job.is_empty());
    }

    #[test]
    fn object_to_primitive_operators_and_result_formatting() {
        assert_eq!(
            eval_fresh("\"x\" + { toString() { return \"y\"; } }").expect("concat"),
            "xy"
        );
        assert_eq!(
            eval_fresh("({ valueOf() { return 3; } }) * 2").expect("multiply"),
            "6"
        );
        assert_eq!(eval_fresh("[1, 2] < [3]").expect("relational"), "true");
        assert_eq!(
            eval_fresh("({ valueOf() { return 1; } }) == 1").expect("loose eq"),
            "true"
        );
        assert_eq!(
            eval_fresh("({ [Symbol.toPrimitive](h) { return h; } }) + \"!\"").expect("exotic"),
            "default!"
        );
        assert_eq!(eval_fresh("[1, 2]").expect("array result"), "1,2");
    }

    #[test]
    fn ic_subclass_method_override_rejects_stale_proto_cache() {
        let source = "class B { m() { return 1; } } class C extends B { m() { return 2; } } \
            function call(x) { return x.m(); } \
            String([call(new B()), call(new C()), call(new B()), call(new C())])";
        assert_eq!(eval_fresh(source).expect("subclass override"), "1,2,1,2");
    }

    #[test]
    fn bigint_pow_and_negative_shifts() {
        assert_eq!(
            eval_fresh("[2n ** 10n, 1n << -1n, 1n >> -1n]").expect("bigint ops"),
            "1024,0,2"
        );
        assert_eq!(
            eval_fresh("1n + 1").expect_err("mixed add").kind,
            ErrorKind::TypeError
        );
    }
}
