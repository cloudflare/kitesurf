// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Realm intrinsics, the prebuilt `RealmSnapshot`, and script evaluation.

use core::sync::atomic::{AtomicBool, Ordering};
use alloc::vec::Vec;

use crate::builtins::install_bootstrap_realm;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{HostClassIds, Vm};

/// `TypedArrayData::kind` for `Int8Array`.
pub const TYPED_INT8: u8 = 0;
/// `TypedArrayData::kind` for `Uint8Array`.
pub const TYPED_UINT8: u8 = 1;
/// `TypedArrayData::kind` for `Uint8ClampedArray`.
pub const TYPED_UINT8_CLAMPED: u8 = 2;
/// `TypedArrayData::kind` for `Int16Array`.
pub const TYPED_INT16: u8 = 3;
/// `TypedArrayData::kind` for `Uint16Array`.
pub const TYPED_UINT16: u8 = 4;
/// `TypedArrayData::kind` for `Int32Array`.
pub const TYPED_INT32: u8 = 5;
/// `TypedArrayData::kind` for `Uint32Array`.
pub const TYPED_UINT32: u8 = 6;
/// `TypedArrayData::kind` for `Float32Array`.
pub const TYPED_FLOAT32: u8 = 7;
/// `TypedArrayData::kind` for `Float64Array`.
pub const TYPED_FLOAT64: u8 = 8;
/// `TypedArrayData::kind` for `Float16Array`.
pub const TYPED_FLOAT16: u8 = 9;
/// `TypedArrayData::kind` for `BigInt64Array`.
pub const TYPED_BIGINT64: u8 = 10;
/// `TypedArrayData::kind` for `BigUint64Array`.
pub const TYPED_BIGUINT64: u8 = 11;
/// `TypedArrayData::kind` sentinel for `DataView` objects.
pub const TYPED_DATA_VIEW: u8 = 255;

/// The prototype of a kind of built-in iterator and the `next` method it started with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IteratorIds {
    pub proto: Option<ObjectId>,
    pub next: Option<ObjectId>,
}

/// Coupling constants between the VM and its bootstrap realm.
/// The bootstrap installs core prototypes once; fresh realms clone the snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Intrinsics {
    pub object_proto: Option<ObjectId>,
    pub object_ctor: Option<ObjectId>,
    pub object_value_of: Option<ObjectId>,
    pub object_to_string: Option<ObjectId>,
    pub function_proto: Option<ObjectId>,
    pub function_call: Option<ObjectId>,
    pub function_apply: Option<ObjectId>,
    pub bound_template: Option<ObjectId>,
    pub array_proto: Option<ObjectId>,
    pub array_ctor: Option<ObjectId>,
    pub array_to_string: Option<ObjectId>,
    pub array_join: Option<ObjectId>,
    pub date_proto: Option<ObjectId>,
    pub date_ctor: Option<ObjectId>,
    pub date_to_json: Option<ObjectId>,
    pub date_to_iso_string: Option<ObjectId>,
    pub date_value_of: Option<ObjectId>,
    pub date_to_primitive: Option<ObjectId>,
    pub string_proto: Option<ObjectId>,
    pub number_proto: Option<ObjectId>,
    pub symbol_proto: Option<ObjectId>,
    pub boolean_proto: Option<ObjectId>,
    pub error_proto: Option<ObjectId>,
    pub type_error_proto: Option<ObjectId>,
    pub range_error_proto: Option<ObjectId>,
    pub reference_error_proto: Option<ObjectId>,
    pub syntax_error_proto: Option<ObjectId>,
    pub eval_error_proto: Option<ObjectId>,
    pub uri_error_proto: Option<ObjectId>,
    pub regexp_proto: Option<ObjectId>,
    pub regexp_ctor: Option<ObjectId>,
    pub bigint_proto: Option<ObjectId>,
    pub array_buffer_proto: Option<ObjectId>,
    pub shared_array_buffer_proto: Option<ObjectId>,
    pub array_buffer_ctor: Option<ObjectId>,
    pub shared_array_buffer_ctor: Option<ObjectId>,
    pub typed_array_proto: Option<ObjectId>,
    pub typed_array_length_getter: Option<ObjectId>,
    pub typed_array_protos: [Option<ObjectId>; 12],
    pub typed_array_ctors: [Option<ObjectId>; 12],
    /// `%TypedArray%.prototype[Symbol.iterator]`, which is `values`, not the array one.
    pub typed_array_values: Option<ObjectId>,
    pub uint8_array_proto: Option<ObjectId>,
    pub uint32_array_proto: Option<ObjectId>,
    pub int32_array_proto: Option<ObjectId>,
    pub float64_array_proto: Option<ObjectId>,
    pub data_view_proto: Option<ObjectId>,
    pub array_values: Option<ObjectId>,
    pub array_iterator: IteratorIds,
    /// The shape of an array iterator that has only its three hidden fields.
    pub array_iterator_shape: Option<crate::value::ShapeId>,
    pub map_proto: Option<ObjectId>,
    pub set_proto: Option<ObjectId>,
    pub weak_map_proto: Option<ObjectId>,
    pub weak_set_proto: Option<ObjectId>,
    pub map_ctor: Option<ObjectId>,
    pub set_ctor: Option<ObjectId>,
    pub map_entries: Option<ObjectId>,
    pub set_values: Option<ObjectId>,
    pub map_iterator: IteratorIds,
    pub set_iterator: IteratorIds,
    pub collection_iterator_shape: Option<ShapeId>,
    pub sloppy_arguments_shape: Option<ShapeId>,
    pub regexp_iterator: IteratorIds,
    pub generator: IteratorIds,
    pub generator_return: Option<ObjectId>,
    pub async_generator: IteratorIds,
    /// `Iterator.prototype[Symbol.iterator]`, which only returns its receiver. Generators and
    /// all other built-in iterators inherit it.
    pub iterator_self: Option<ObjectId>,
    pub async_iterator_self: Option<ObjectId>,
    /// The shape of the objects that the `next` methods of built-in iterators return. Shapes are
    /// never freed, so this needs no root.
    pub iter_result_shape: Option<ShapeId>,
    pub error_ctor: Option<ObjectId>,
    pub error_stack_getter: Option<ObjectId>,
    pub error_stack_setter: Option<ObjectId>,
    pub type_error_ctor: Option<ObjectId>,
    pub error_stack_pair: Option<ObjectId>,
    pub error_shape: Option<ShapeId>,
    pub error_msg_shape: Option<ShapeId>,
    pub error_ctor_shape: Option<ShapeId>,
    pub error_stack_limit_offset: u16,
    pub throw_type_error: Option<ObjectId>,
    pub host_classes: HostClassIds,
    pub promise: PromiseIntrinsics,
    pub static_holders: [Option<ObjectId>; 6],
}

/// The originals that engine code uses whatever the page does to the globals, and that a
/// promise is compared with to find out whether its protocol was changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromiseIntrinsics {
    pub ctor: Option<ObjectId>,
    pub proto: Option<ObjectId>,
    pub then: Option<ObjectId>,
    pub resolve: Option<ObjectId>,
    pub species: Option<ObjectId>,
    pub aggregate_error_proto: Option<ObjectId>,
    pub function_shape: Option<ShapeId>,
    pub function_index: u32,
}

impl IteratorIds {
    fn visit_roots(&self, visit: &mut impl FnMut(ObjectId)) {
        let IteratorIds { proto, next } = *self;
        for id in [proto, next].into_iter().flatten() {
            visit(id);
        }
    }
}

impl PromiseIntrinsics {
    fn visit_roots(&self, visit: &mut impl FnMut(ObjectId)) {
        let PromiseIntrinsics {
            ctor,
            proto,
            then,
            resolve,
            species,
            aggregate_error_proto,
            function_shape: _,
            function_index: _,
        } = *self;
        for id in [ctor, proto, then, resolve, species, aggregate_error_proto]
            .into_iter()
            .flatten()
        {
            visit(id);
        }
    }
}

impl Intrinsics {
    pub(crate) fn is_rooted_static(&self, id: ObjectId) -> bool {
        self.object_ctor == Some(id)
            || self.array_ctor == Some(id)
            || self.promise.ctor == Some(id)
            || self.static_holders.contains(&Some(id))
    }

    pub(crate) fn is_rooted_proto(&self, id: ObjectId) -> bool {
        [
            self.object_proto,
            self.array_proto,
            self.date_proto,
            self.map_proto,
            self.set_proto,
            self.weak_map_proto,
            self.weak_set_proto,
            self.function_proto,
            self.regexp_proto,
            self.data_view_proto,
            self.array_buffer_proto,
            self.promise.proto,
            self.generator.proto,
            self.array_iterator.proto,
            self.map_iterator.proto,
            self.set_iterator.proto,
        ]
        .contains(&Some(id))
    }

    /// Visits every intrinsic object id so that the collector keeps all of them alive.
    pub fn visit_roots(&self, visit: &mut impl FnMut(ObjectId)) {
        let Intrinsics {
            object_proto,
            object_ctor,
            object_value_of,
            object_to_string,
            function_proto,
            function_call,
            function_apply,
            bound_template,
            array_proto,
            array_ctor,
            array_to_string,
            array_join,
            date_proto,
            date_ctor,
            date_to_json,
            date_to_iso_string,
            date_value_of,
            date_to_primitive,
            string_proto,
            number_proto,
            boolean_proto,
            error_proto,
            type_error_proto,
            range_error_proto,
            reference_error_proto,
            syntax_error_proto,
            eval_error_proto,
            uri_error_proto,
            regexp_proto,
            regexp_ctor,
            bigint_proto,
            symbol_proto,
            array_buffer_proto,
            shared_array_buffer_proto,
            array_buffer_ctor,
            shared_array_buffer_ctor,
            typed_array_proto,
            typed_array_protos,
            typed_array_ctors,
            typed_array_values,
            uint8_array_proto,
            uint32_array_proto,
            int32_array_proto,
            float64_array_proto,
            data_view_proto,
            array_values,
            array_iterator,
            array_iterator_shape: _,
            map_proto,
            set_proto,
            weak_map_proto,
            weak_set_proto,
            map_ctor,
            set_ctor,
            map_entries,
            set_values,
            map_iterator,
            set_iterator,
            collection_iterator_shape: _,
            sloppy_arguments_shape: _,
            regexp_iterator,
            generator,
            generator_return,
            async_generator,
            iterator_self,
            async_iterator_self,
            iter_result_shape: _,
            error_ctor,
            error_stack_getter,
            error_stack_setter,
            type_error_ctor,
            error_stack_pair,
            error_shape: _,
            error_msg_shape: _,
            error_ctor_shape: _,
            error_stack_limit_offset: _,
            throw_type_error,
            host_classes,
            promise,
            typed_array_length_getter,
            static_holders,
        } = *self;
        for id in [
            object_proto,
            object_ctor,
            object_value_of,
            object_to_string,
            function_proto,
            function_call,
            function_apply,
            bound_template,
            array_proto,
            array_ctor,
            array_to_string,
            array_join,
            date_proto,
            date_ctor,
            date_to_json,
            date_to_iso_string,
            date_value_of,
            date_to_primitive,
            string_proto,
            typed_array_length_getter,
            number_proto,
            boolean_proto,
            error_proto,
            type_error_proto,
            range_error_proto,
            reference_error_proto,
            syntax_error_proto,
            eval_error_proto,
            uri_error_proto,
            regexp_proto,
            regexp_ctor,
            bigint_proto,
            symbol_proto,
            array_buffer_proto,
            shared_array_buffer_proto,
            array_buffer_ctor,
            shared_array_buffer_ctor,
            typed_array_proto,
            typed_array_values,
            uint8_array_proto,
            uint32_array_proto,
            int32_array_proto,
            float64_array_proto,
            data_view_proto,
            array_values,
            map_proto,
            set_proto,
            weak_map_proto,
            weak_set_proto,
            map_ctor,
            set_ctor,
            map_entries,
            set_values,
            iterator_self,
            async_iterator_self,
            generator_return,
            error_ctor,
            error_stack_getter,
            error_stack_setter,
            type_error_ctor,
            error_stack_pair,
            throw_type_error,
        ]
        .into_iter()
        .flatten()
        {
            visit(id);
        }
        for id in typed_array_protos
            .into_iter()
            .chain(typed_array_ctors)
            .flatten()
        {
            visit(id);
        }
        for id in host_classes.into_iter().flatten().flatten() {
            visit(id);
        }
        array_iterator.visit_roots(visit);
        map_iterator.visit_roots(visit);
        set_iterator.visit_roots(visit);
        regexp_iterator.visit_roots(visit);
        generator.visit_roots(visit);
        async_generator.visit_roots(visit);
        promise.visit_roots(visit);
        for id in static_holders.into_iter().flatten() {
            visit(id);
        }
    }
}

struct BootstrapHost;

impl HostHooks<Vm> for BootstrapHost {}

static INTERPRETER_PRIMED: AtomicBool = AtomicBool::new(false);

impl Vm {
    /// Runs empty `run_u32` entries once per Wasm instance so V8 starts optimizing
    /// the interpreter loop while bootstrap, host wiring, and parsing run.
    pub fn prime_interpreter(&mut self) {
        self.prime_interpreter_with(&INTERPRETER_PRIMED);
    }

    fn prime_interpreter_with(&mut self, primed: &AtomicBool) -> bool {
        if !self.frames.is_empty() || primed.swap(true, Ordering::Relaxed) {
            return false;
        }
        let calls = crate::platform::PRIME_INTERPRETER_CALLS;
        if calls != 0 {
            crate::vm::slot::with_slot(self, |vm| {
                let mut host = BootstrapHost;
                for _ in 0..calls {
                    core::hint::black_box(vm.run_bytecode(&mut host));
                }
            });
        }
        true
    }
}

/// Options that control a realm's installed surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RealmOptions {
    /// Installs proposal builtins and parser syntax that pages do not have.
    pub proposals: bool,
    /// Deferred function compilation policy; the default policy compiles eagerly.
    pub lazy: crate::compiler::lazy_store::LazyPolicy,
}

impl RealmOptions {
    /// Returns options with proposal builtins enabled.
    pub fn with_proposals() -> Self {
        Self {
            proposals: true,
            ..Self::default()
        }
    }
}

/// One live JavaScript realm: a VM with bootstrap intrinsics installed.
pub struct Realm {
    /// The register VM owning the heap, atoms, chunks, and globals.
    pub vm: Vm,
    /// Core prototype ids installed by the bootstrap.
    pub intrinsics: Intrinsics,
}

impl Realm {
    /// Builds a fresh realm from the shared snapshot.
    pub fn new() -> Result<Self, JsError> {
        Self::with_options(RealmOptions::default())
    }

    /// Builds a fresh realm with the given options from a shared snapshot.
    pub fn with_options(options: RealmOptions) -> Result<Self, JsError> {
        let seen = if options.proposals {
            &PROPOSALS_REALM_SEEN
        } else {
            &DEFAULT_REALM_SEEN
        };
        if !seen.swap(true, Ordering::AcqRel) && snapshot_cell(options.proposals).get().is_none() {
            let mut vm = Vm::new();
            vm.prime_interpreter();
            return Self::bootstrap(vm, options);
        }
        Ok(RealmSnapshot::shared_with(options)?.instantiate_with(options))
    }

    /// Builds a fresh realm with proposal builtins enabled.
    pub fn with_proposals() -> Result<Self, JsError> {
        Self::with_options(RealmOptions::with_proposals())
    }

    /// Builds a fresh realm directly without caching a static snapshot copy.
    pub fn new_unshared() -> Result<Self, JsError> {
        Self::new_unshared_with_options(RealmOptions::default())
    }

    /// Builds a fresh realm directly with the given options.
    pub fn new_unshared_with_options(options: RealmOptions) -> Result<Self, JsError> {
        Self::bootstrap(Vm::new(), options)
    }

    /// Builds a realm for build-time pre-initialization with fixed atom seed 0.
    /// Call `rekey()` at runtime before executing page scripts.
    pub fn new_for_preinit() -> Result<Self, JsError> {
        Self::bootstrap(Vm::with_atom_seed(0), RealmOptions::default())
    }

    /// Re-keys the realm's atom table with the runtime instance hash seed.
    pub fn rekey(&mut self) {
        self.vm.rekey();
    }

    fn bootstrap(mut vm: Vm, options: RealmOptions) -> Result<Self, JsError> {
        vm.proposals = options.proposals;
        let mut host = BootstrapHost;
        let intrinsics = install_bootstrap_realm(&mut vm, &mut host)?;
        vm.intrinsics = intrinsics;
        shrink_snapshot(&mut vm);
        apply_lazy_options(&mut vm, options.lazy);
        Ok(Self { vm, intrinsics })
    }

    /// Parses, compiles, and executes `src`, returning its completion value.
    pub fn eval_value(
        &mut self,
        src: &str,
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.vm.eval_source(src, host)
    }
}

/// Prebuilt realm state cloned with one `memcpy` per owning buffer.
#[derive(Clone)]
pub struct RealmSnapshot {
    vm: Vm,
    intrinsics: Intrinsics,
}

static SHARED_SNAPSHOT: crate::platform::OnceSlot<Result<RealmSnapshot, JsError>> =
    crate::platform::OnceSlot::new();
static SHARED_PROPOSALS_SNAPSHOT: crate::platform::OnceSlot<Result<RealmSnapshot, JsError>> =
    crate::platform::OnceSlot::new();
static DEFAULT_REALM_SEEN: AtomicBool = AtomicBool::new(false);
static PROPOSALS_REALM_SEEN: AtomicBool = AtomicBool::new(false);

fn snapshot_cell(
    proposals: bool,
) -> &'static crate::platform::OnceSlot<Result<RealmSnapshot, JsError>> {
    if proposals {
        &SHARED_PROPOSALS_SNAPSHOT
    } else {
        &SHARED_SNAPSHOT
    }
}

impl RealmSnapshot {
    /// Builds a realm snapshot with the bootstrap builtins installed.
    pub fn build() -> Result<Self, JsError> {
        Self::build_with(RealmOptions::default())
    }

    /// Builds a realm snapshot with the given options.
    pub fn build_with(options: RealmOptions) -> Result<Self, JsError> {
        let mut vm = Vm::new();
        vm.prime_interpreter();
        vm.proposals = options.proposals;
        let mut host = BootstrapHost;
        let intrinsics = install_bootstrap_realm(&mut vm, &mut host)?;
        vm.intrinsics = intrinsics;
        shrink_snapshot(&mut vm);
        Ok(Self { vm, intrinsics })
    }

    /// Returns the process-wide lazily built snapshot.
    pub fn shared() -> Result<&'static Self, JsError> {
        Self::shared_with(RealmOptions::default())
    }

    /// Returns the cached snapshot for `options`.
    pub fn shared_with(options: RealmOptions) -> Result<&'static Self, JsError> {
        let cell = snapshot_cell(options.proposals);
        match cell.get_or_init(|| Self::build_with(options)) {
            Ok(snapshot) => Ok(snapshot),
            Err(error) => Err(error.clone()),
        }
    }

    /// Clones the initialized VM state into an independent fresh realm.
    pub fn instantiate(&self) -> Realm {
        self.instantiate_with(RealmOptions {
            proposals: self.vm.proposals,
            ..Default::default()
        })
    }

    /// Clones the initialized VM state and applies `options`.
    pub fn instantiate_with(&self, options: RealmOptions) -> Realm {
        let mut vm = self.vm.clone();
        vm.prime_interpreter();
        vm.proposals = options.proposals;
        apply_lazy_options(&mut vm, options.lazy);
        Realm {
            vm,
            intrinsics: self.intrinsics,
        }
    }
}

fn apply_lazy_options(vm: &mut Vm, lazy: crate::compiler::lazy_store::LazyPolicy) {
    #[cfg(test)]
    let force = lazy.force || crate::compiler::lazy_store::force_from_env();
    #[cfg(not(test))]
    let force = lazy.force;
    if force {
        vm.enable_lazy_compilation_forced();
    } else if cfg!(feature = "preparse_all") {
        vm.enable_lazy_compilation(1);
    } else if lazy.min_bytes > 0 {
        vm.enable_lazy_compilation(lazy.min_bytes);
    }
}

fn shrink_snapshot(vm: &mut Vm) {
    vm.regs = Vec::new();
    vm.regs_limit = 0;
    vm.heap.cells.shrink_to_fit();
    vm.heap.page_class.shrink_to_fit();
    vm.globals.shrink_to_fit();
    vm.global_index.shrink_to_fit();
    vm.natives.shrink_to_fit();
    vm.native_objects.shrink_to_fit();
    vm.proto_cache.reset();
    crate::vm::name_lists::clear_cached(vm);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "gc_zeal"))]
    use alloc::format;
    #[cfg(not(feature = "gc_zeal"))]
    use alloc::string::{String, ToString};

    #[test]
    fn proposals_option_controls_proposal_builtins_and_syntax() {
        #[cfg(feature = "temporal")]
        let (probe, off, on) = (
            "['ArrayBuffer.prototype.sliceToImmutable', \
              'FinalizationRegistry.prototype.cleanupSome', \
              'Iterator.prototype.chunks', 'Iterator.prototype.windows', \
              'Promise.allKeyed', 'Promise.allSettledKeyed', \
              'Temporal.Duration.prototype[Symbol.toPrimitive]'] \
              .map(function (path) { return typeof eval(path) }).join(',')",
            "undefined,undefined,undefined,undefined,undefined,undefined,undefined",
            "function,function,function,function,function,function,function",
        );
        #[cfg(not(feature = "temporal"))]
        let (probe, off, on) = (
            "['ArrayBuffer.prototype.sliceToImmutable', \
              'FinalizationRegistry.prototype.cleanupSome', \
              'Iterator.prototype.chunks', 'Iterator.prototype.windows', \
              'Promise.allKeyed', 'Promise.allSettledKeyed'] \
              .map(function (path) { return typeof eval(path) }).join(',')",
            "undefined,undefined,undefined,undefined,undefined,undefined",
            "function,function,function,function,function,function",
        );
        assert_eq!(crate::eval_fresh(probe).expect("default realm"), off);
        assert_eq!(
            crate::eval_fresh_with_options(probe, RealmOptions::with_proposals())
                .expect("proposals realm"),
            on
        );
        let error = crate::Realm::new()
            .expect("realm")
            .eval_value("import.defer('./x')", &mut crate::DefaultHost)
            .expect_err("default realm rejects phase import");
        assert_eq!(error.kind, crate::error::ErrorKind::SyntaxError);
        let error = crate::Realm::new()
            .expect("realm")
            .eval_value("import.source('./x')", &mut crate::DefaultHost)
            .expect_err("default realm rejects phase import");
        assert_eq!(error.kind, crate::error::ErrorKind::SyntaxError);
        let mut realm = Realm::with_proposals().expect("proposals realm");
        let error = realm
            .eval_value("import.defer('./x')", &mut crate::DefaultHost)
            .expect_err("proposals realm parses phase import");
        assert_ne!(error.kind, crate::error::ErrorKind::SyntaxError);
    }

    #[test]
    fn lazy_option_controls_deferred_function_compilation() {
        let lazy = crate::compiler::lazy_store::LazyPolicy {
            min_bytes: 0,
            force: true,
        };
        let mut realm = Realm::with_options(RealmOptions {
            proposals: false,
            lazy,
        })
        .expect("lazy realm");
        let value = realm
            .eval_value("function f() { return 2 } f()", &mut crate::DefaultHost)
            .expect("eval");
        assert_eq!(value.as_i32(), Some(2));
        let (created, compiled, _) = realm.vm.lazy_run_stats();
        assert!(created >= 1);
        assert!(compiled >= 1);
    }

    #[test]
    fn page_surface_hides_engine_internals() {
        let probe = "[Object.getOwnPropertyNames(globalThis).filter(function (n) { \
                      return n.indexOf('__ks') === 0 || n.charCodeAt(0) === 0; }).length, \
                      typeof AsyncGeneratorFunction, typeof GeneratorFunction, \
                      typeof AsyncFunction, typeof __ks_slot_get, \
                      Object.hasOwn(Function.prototype, '__ks_generator_intrinsics__'), \
                      Object.getOwnPropertyNames(RegExp).filter(function (n) { \
                        return n.charCodeAt(0) === 0; }).length, \
                      Object.getOwnPropertyNames(/a/).filter(function (n) { \
                        return n.charCodeAt(0) === 0; }).length].join('|')";
        assert_eq!(
            crate::eval_fresh(probe).expect("surface"),
            "0|undefined|undefined|undefined|undefined|false|0|0"
        );
        let promises = "[Object.hasOwn(Promise.all, 'prototype'), Object.hasOwn(Object.getPrototypeOf, 'prototype'), \
              Object.hasOwn(Object.getOwnPropertyDescriptor(Iterator.prototype, 'constructor').get, 'prototype')].join('|')";
        assert_eq!(
            crate::eval_fresh(promises).expect("methods"),
            "false|false|false"
        );
    }

    #[test]
    fn a_thread_that_cannot_block_refuses_to_wait() {
        let mut realm = Realm::new().expect("realm");
        let source = "(() => { const log = []; const cell = new Int32Array(new SharedArrayBuffer(4)); \
            const attempt = (f) => { try { log.push(f()) } catch (e) { log.push(e.name) } }; \
            attempt(() => Atomics.wait(cell, 0, 0, 0)); attempt(() => Atomics.wait(cell, 0, 1, 0)); \
            attempt(() => Atomics.wait(cell, 9, 0, 0)); attempt(() => Atomics.notify(cell, 0)); \
            attempt(() => Atomics.waitAsync(cell, 0, 1).value); return log.join() })()";
        for (can_block, expected) in [
            (true, "timed-out,not-equal,RangeError,0,not-equal"),
            (false, "TypeError,TypeError,RangeError,0,not-equal"),
        ] {
            realm.vm.can_block = can_block;
            let value = realm.eval_value(source, &mut crate::DefaultHost);
            let text = value.expect("eval").as_string().expect("text");
            let text = realm.vm.heap.strings.to_rust_string_lossy(text);
            assert_eq!(text, expected);
        }
    }

    #[test]
    fn second_realm_is_isolated_from_first_and_snapshot_drops_proto_cache() {
        let mut host = crate::DefaultHost;
        let mut first = Realm::new().expect("first");
        first
            .eval_value(
                "Object.prototype.leakedProp = 1; globalThis.leakedGlobal = 2;",
                &mut host,
            )
            .expect("mutate first");
        let mut second = Realm::new().expect("second");
        let value = second
            .eval_value(
                "typeof Object.prototype.leakedProp + '|' + typeof globalThis.leakedGlobal",
                &mut host,
            )
            .expect("eval second");
        let text = value.as_string().expect("string");
        assert_eq!(
            second.vm.heap.strings.to_rust_string_lossy(text),
            "undefined|undefined"
        );
        second
            .eval_value(
                "Object.prototype.secondLeak = 3; globalThis.secondGlobal = 4;",
                &mut host,
            )
            .expect("mutate second");
        let mut third = Realm::new().expect("third");
        let value = third
            .eval_value(
                "typeof Object.prototype.secondLeak + '|' + typeof globalThis.secondGlobal",
                &mut host,
            )
            .expect("eval third");
        let text = value.as_string().expect("string");
        assert_eq!(
            third.vm.heap.strings.to_rust_string_lossy(text),
            "undefined|undefined"
        );
        let snapshot = RealmSnapshot::build().expect("snapshot");
        assert!(snapshot.vm.proto_cache.is_empty());
    }

    #[test]
    fn snapshot_instances_are_independent() {
        let snapshot = RealmSnapshot::build().expect("snapshot");
        let mut first = snapshot.instantiate();
        let mut second = snapshot.instantiate();
        let mut host = crate::DefaultHost;
        let value = first
            .eval_value("var x = 41; x + 1", &mut host)
            .expect("first eval");
        assert_eq!(value.as_i32(), Some(42));
        let error = second
            .eval_value("x", &mut host)
            .expect_err("isolated global");
        assert_eq!(error.kind, crate::error::ErrorKind::ReferenceError);
        assert_eq!(crate::eval_fresh("2 * 3").expect("fresh"), "6");
        assert_eq!(
            crate::eval_fresh("typeof missingName").expect("fresh"),
            "undefined"
        );
    }

    #[cfg(not(feature = "gc_zeal"))]
    fn extract_template(text: &str, marker: &str) -> Option<String> {
        let idx = text.find(marker)?;
        let body_start = idx + marker.len();
        let bytes = text.as_bytes();
        let mut i = body_start;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'`' {
                return Some(unescape_template(&text[body_start..i]));
            }
            i += 1;
        }
        None
    }

    #[cfg(not(feature = "gc_zeal"))]
    fn unescape_template(body: &str) -> String {
        let mut out = String::with_capacity(body.len());
        let mut chars = body.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.peek().copied() {
                Some('\\') | Some('`') | Some('$') => out.push(chars.next().unwrap_or('\\')),
                Some('\n') => {
                    chars.next();
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                    chars.next();
                }
                None => out.push('\\'),
            }
        }
        out
    }

    #[cfg(not(feature = "gc_zeal"))]
    fn compile_case_source(text: &str) -> Option<String> {
        let chunk = extract_template(text, "chunks.push(`")?;
        let footer = extract_template(text, "const footer = `")?;
        let mut out = String::new();
        for i in 0..80usize {
            let piece = chunk
                .replace("${i + 3}", &(i + 3).to_string())
                .replace("${i}", &i.to_string());
            out.push_str(&piece);
        }
        let makers = (0..80)
            .map(|i| format!("make{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let helpers = (0..80)
            .map(|i| format!("helper{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(
            &footer
                .replace("${makers.join(\", \")}", &makers)
                .replace("${helpers.join(\", \")}", &helpers),
        );
        Some(out)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[test]
    fn core_boa_cases_have_exact_output_parity() {
        let text = include_str!("../../../scripts/hotpath/boa-cases.mjs");
        let specs = [
            ("numeric", "const numericSource = `", "12171917"),
            ("crypto", "const cryptoSource = `", "759605511"),
            ("oop", "const oopSource = `", "2227002"),
            ("splay", "const splaySource = `", "53827"),
            ("compile", "const compile = compileSource();", "517780"),
            ("deltablue", "const deltaBlueSource = `", "27767"),
            ("raytrace", "const raytraceSource = `", "-1238481180"),
            ("binary", "const binarySource = `", "-1270328464"),
        ];
        for (name, marker, expected) in specs {
            let source = if name == "compile" {
                compile_case_source(text).expect("compile case")
            } else {
                extract_template(text, marker).expect("case source")
            };
            let got = crate::eval_fresh(&source).unwrap_or_else(|error| {
                panic!("boa.{name} failed: {error}");
            });
            assert_eq!(got, expected, "boa.{name}");
        }
        assert_eq!(crate::eval_fresh("1 + 1").expect("negative control"), "2");
    }

    #[test]
    fn prime_interpreter_leaves_vm_state_unchanged() {
        let mut realm = Realm::new_unshared().expect("unshared realm");
        let vm = &mut realm.vm;
        vm.reset_fuel(10_000);
        let before = (
            vm.fuel,
            vm.heap.gc_count(),
            vm.tier_up.threshold,
            vm.tier_up_yields,
            vm.stack_weight,
            vm.native_depth,
            vm.heap.live_bytes(),
        );
        let primed = AtomicBool::new(false);
        assert!(vm.prime_interpreter_with(&primed));
        assert!(primed.load(Ordering::Relaxed));
        assert_eq!(
            (
                vm.fuel,
                vm.heap.gc_count(),
                vm.tier_up.threshold,
                vm.tier_up_yields,
                vm.stack_weight,
                vm.native_depth,
                vm.heap.live_bytes(),
            ),
            before
        );
        assert!(!vm.prime_interpreter_with(&primed));
    }

    #[test]
    fn prime_interpreter_skips_active_call_stack() {
        static TEST_FLAG: AtomicBool = AtomicBool::new(false);
        fn probe(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            assert!(!vm.frames.is_empty());
            assert!(!vm.prime_interpreter_with(&TEST_FLAG));
            assert!(!TEST_FLAG.load(Ordering::Relaxed));
            Ok(Value::from_i32(42))
        }

        TEST_FLAG.store(false, Ordering::Relaxed);
        let mut realm = Realm::new_unshared().expect("unshared realm");
        let atom = realm.vm.atoms.intern("__probePrime");
        let func = realm.vm.register_native(atom, probe);
        realm.vm.declare_global(atom, func, true);
        let value = realm
            .eval_value("__probePrime()", &mut crate::DefaultHost)
            .expect("eval");
        assert_eq!(value.as_i32(), Some(42));
        assert!(!TEST_FLAG.load(Ordering::Relaxed));
        assert!(realm.vm.prime_interpreter_with(&TEST_FLAG));
        assert!(TEST_FLAG.load(Ordering::Relaxed));
    }

    #[test]
    fn preinit_realm_leaves_seed_unread_and_rekey_preserves_atoms() {
        use crate::atom::Atom;

        let raw_before = crate::hash::raw_seed_for_test();
        let reads_before = crate::hash::seed_reads_for_test();
        let mut realm = Realm::new_for_preinit().expect("preinit realm");
        let custom_a = realm.vm.atoms.intern("preinit_custom_alpha");
        let custom_b = realm.vm.atoms.intern("preinit_custom_beta");
        let global_this = realm
            .vm
            .atoms
            .find("globalThis")
            .expect("bootstrap globalThis");

        assert_eq!(crate::hash::seed_reads_for_test(), reads_before);
        if raw_before == 0 {
            assert_eq!(crate::hash::raw_seed_for_test(), 0);
        }
        assert_eq!(realm.vm.atoms.seed_for_test(), 0);

        realm.rekey();
        let live_seed = crate::hash::raw_seed_for_test();
        assert_ne!(live_seed, 0);
        assert_eq!(realm.vm.atoms.seed_for_test(), live_seed);

        for (atom, name) in [
            (Atom::PROTOTYPE, "prototype"),
            (Atom::LENGTH, "length"),
            (Atom::TO_STRING, "toString"),
            (Atom::ENTRIES, "entries"),
            (global_this, "globalThis"),
            (custom_a, "preinit_custom_alpha"),
            (custom_b, "preinit_custom_beta"),
        ] {
            assert_eq!(realm.vm.atoms.find(name), Some(atom), "{name}");
            assert_eq!(realm.vm.atoms.intern(name), atom, "{name}");
            assert_eq!(realm.vm.atoms.resolve(atom), Some(name), "{name}");
        }
    }
}
