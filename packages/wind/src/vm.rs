// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim register VM: state, execution entrypoints, roots, and tier-up trampoline.

mod call;
mod call_cold;
mod clone;
pub(crate) mod call_text;
mod collect;
pub(crate) use call::{
    Callback, bound_function, call_reaction_handler, call_reaction_handler_slot, closure_payload,
    collect_js_iterator, fast_prototype, find_plain, mark_shortcuts, raise_regexp_error,
    replace_in_loop, resolve_bound_new_target, sort_in_loop, trivial_sub_comparator,
    with_callback_dyn, with_microtask_drain,
};
pub(crate) use call::{
    call_plain_trap, fast_proxy_delete, fast_proxy_get, fast_proxy_has, fast_proxy_set,
};
pub(crate) use call::instance::class_for_create;
pub(crate) use call_cold::BOUND_CHUNK_FLAG;
pub(crate) use call_cold::construct_value as construct_value_inner;
pub(crate) use call_cold::context_new_target;
pub(crate) use call_cold::mark_new_target_prototype_read;
pub(crate) use instance_of::constructor_prototype;
pub(crate) use call_cold::{is_private_atom, value_is_constructor};
pub(crate) mod ext;
pub(crate) use ext::define_on_window;
pub use ext::is_language_global;
pub(crate) use ext::sync_global_definition;
mod code;
mod code_store;
pub use code_store::SharedCodeStore;
#[macro_use]
mod compare_jumps;
mod indexed_ops;
mod packed;
mod dispatch;
mod dispatch_cold;
#[cfg(any(test, debug_assertions))]
mod raw_check;
pub(crate) mod eval_scope;
mod exception;
pub(crate) use exception::{caught_value, thrown_error};
mod fast_ops;
mod frame;
mod global_cache;
pub use global_cache::{GlobalBinding, GlobalIndex};
mod host_class;
mod host_roots;
pub use host_roots::HostRoots;
mod ic;
pub(crate) use ic::{lookup as lookup_data, place, probe_place};
mod ic_cold;
mod inherited_set;
mod iter;
pub(crate) mod known_error;
pub(crate) mod name_lists;
pub(crate) mod property_errors;
mod keyed;
pub use iter::plain_array_items;
pub(crate) use iter::{GenOp, advance_builtin, generator_method, iterator_ids};
pub(crate) use iter::{iter_result_shape, make_iter_result, remember_generators};
pub(crate) use iter::{
    ARRAY_CONCAT_INTACT, ARRAY_SPECIES_INTACT, array_concat_intact, array_from_values,
    array_species_intact, arrays_are_intact, collect_plain, is_plain_map, is_plain_set, new_array,
    object_with, regexp_iter_self_intact, sets_are_intact, string_is_intact,
};
pub(crate) mod lazy;
mod bigint_fast;
pub(crate) mod ops;
pub(crate) mod plain_object;
pub(crate) mod arguments;
mod private_errors;
mod private_members;
mod private_ops;
mod prop_policy;
pub(crate) mod property;
pub(crate) mod property_cold;
mod reclaim;
mod reflect_api;
mod run;
pub(crate) mod slot;
mod stack_guard;
mod string_key;
mod super_construct;
pub(crate) use stack_guard::{NativeCallGuard, StackWeightGuard};
mod instance_of;
pub(crate) mod upvalue;
mod wide_ops;
#[cfg(test)]
mod loop_tests;
#[cfg(test)]
mod stack_limit_tests;
// The gc_zeal build collects before every allocation, so a loop never finds a collection due
// there and never asks the embedder.
#[cfg(all(test, not(feature = "gc_zeal")))]
mod collect_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod undetectable_tests;

pub use frame::{
    CallFrame, CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY,
    FRAME_IS_GENERATOR, FRAME_IS_GUARDED, FRAME_IS_INVOKE, FRAME_IS_STRICT, MAX_CALL_DEPTH,
    PendingCompletion,
};
pub use property::{
    delete_property, get_element, get_own_property_desc, get_property, has_property,
    own_enumerable_keys, set_element, set_property,
};
pub(crate) use property::{atom_key_value, typed_array_get};
pub(crate) use iter::{
    async_generator_next, async_generator_return, async_generator_throw, resume_async_fn,
    resume_async_generator, step_property,
};
pub use reflect_api::{
    define_own_property, delete_element, has_element, is_extensible, own_property_keys,
    prevent_extensions,
};
pub use run::{PreparedScript, VmRunGuard};
pub use host_class::{HostClassIds, NativeFn, host_class_names};
pub(crate) use host_class::{host_date_time, install as install_host_classes};
pub use upvalue::OpenUpvalue;
pub(crate) use upvalue::{materialize_closure_meta, observe_closure_meta};
pub(crate) use ic::inherits_no_index;

/// Returns whether `value` is callable through the canonical property helper.
pub fn is_callable(vm: &Vm, value: Value) -> bool {
    is_callable_inner(vm, value)
}

pub(crate) fn is_callable_inner(vm: &Vm, value: Value) -> bool {
    crate::builtins::proxy::is_callable_value(vm, value)
}

use alloc::sync::Arc;
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::collections::{FxHashMap, FxHashSet};

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::{ChunkArena, ExtOp, Opcode, VerifiedChunkBody, encode_abx};
use crate::error::{ErrorKind, JsError, TerminationReason};
use crate::heap::{Heap, ObjectKind, ObjHeader, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::realm::Intrinsics;
use crate::value::{ChunkId, ObjectId, ShapeId, UpvalId, Value};

/// Back-edge count before the first tier-up yield.
pub const TIER_UP_BACK_EDGES: u32 = 4096;
/// Largest number of back-edges between two tier-up yields, once the interval stops doubling.
pub const MAX_TIER_UP_INTERVAL: u32 = 65_536;
/// Maximum dense element slots materialized by array length growth.
pub(crate) const MAX_DENSE_ARRAY_LEN: u32 = crate::builtins::MAX_DENSE_ARRAY_LEN;
pub const FUEL_EXHAUSTED_MESSAGE: &str =
    "RuntimeLimitError: reached the maximum number of iteration loops on this execution";
pub const POISONED_VM_MESSAGE: &str = "VM instance is poisoned after an internal panic";
/// Native work units per fuel step: one dense element or string code unit is a unit, and an
/// element access through the property protocol (`ELEMENT_ACCESS_WORK`) is a quarter step.
pub(crate) const NATIVE_WORK_PER_STEP: u64 = 32;
/// Regex work units per fuel step: matching charges loops, backtracks, and scanned input.
pub(crate) const REGEX_WORK_PER_STEP: u64 = 2;
pub(crate) const ELEMENT_ACCESS_WORK: u64 = 8;

/// Computes the remaining regex work units from preloaded `fuel` and `rem`.
/// Returns `u64::MAX` when unbounded so hot paths can skip charging altogether.
#[inline(always)]
pub(crate) fn regex_budget_of(fuel: u64, rem: u64) -> u64 {
    if fuel == u64::MAX {
        u64::MAX
    } else {
        fuel.saturating_mul(REGEX_WORK_PER_STEP).saturating_sub(rem)
    }
}

/// Charges `units` of regex work using preloaded `(cur_fuel, cur_rem)` without a `JsError`.
/// Returns `false` on exhaustion while leaving both fields unchanged for fallback or raise.
#[inline(always)]
pub(crate) fn apply_regex_fuel(
    fuel: &mut u64,
    rem: &mut u64,
    cur_fuel: u64,
    cur_rem: u64,
    units: u64,
) -> bool {
    const _: () = assert!(REGEX_WORK_PER_STEP.is_power_of_two());
    let total = cur_rem.saturating_add(units);
    let steps = total / REGEX_WORK_PER_STEP;
    if steps != 0 {
        if cur_fuel <= steps {
            return false;
        }
        *fuel = cur_fuel - steps;
    } else if cur_fuel == 0 {
        return false;
    }
    let next_rem = total & (REGEX_WORK_PER_STEP - 1);
    if next_rem != cur_rem {
        *rem = next_rem;
    }
    true
}

/// Encodes a two-word `Opcode::Ext` instruction matching the compiler emitter.
pub fn encode_ext(op: ExtOp, arg0: u16, payload: u32) -> [u32; 2] {
    [encode_abx(Opcode::Ext, op as u8, arg0), payload]
}

/// Decodes the cold sub-opcode byte from an `Opcode::Ext` header.
pub(crate) fn decode_extop(byte: u8) -> Option<ExtOp> {
    ExtOp::from_byte(byte)
}

/// Sign-extends a 24-bit jump payload.
pub(crate) fn sign_extend_24(value: u32) -> i64 {
    let raw = (value & 0x00FF_FFFF) as i32;
    i64::from((raw << 8) >> 8)
}

#[inline(never)]
pub(crate) fn new_object(vm: &mut Vm, bx: u16) -> Value {
    let class = SlabClass::from_u8((bx >> 13) as u8).unwrap_or(SlabClass::Class0);
    let low = bx & crate::compiler::bytecode::NEW_OBJECT_LOW_MASK;
    let presized = bx & crate::compiler::bytecode::NEW_OBJECT_PRESIZE != 0;
    let shape = if presized {
        ShapeId::EMPTY
    } else {
        let candidate = ShapeId(u32::from(low));
        if candidate == ShapeId::EMPTY
            || (candidate.is_dynamic() && vm.heap.shapes.shape(candidate).is_some())
        {
            candidate
        } else {
            ShapeId::EMPTY
        }
    };
    let id = if shape == ShapeId::EMPTY {
        #[cfg(not(feature = "gc_zeal"))]
        let id = vm
            .heap
            .alloc_ordinary_empty_fast(class, vm.intrinsics.object_proto);
        #[cfg(feature = "gc_zeal")]
        let id = vm.alloc_ordinary_empty(class, vm.intrinsics.object_proto);
        id
    } else {
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = shape;
        header.proto = vm.intrinsics.object_proto;
        vm.rooted_alloc_object(class, header)
    };
    if presized {
        let inline = usize::from(vm.heap.inline_cap(id));
        if usize::from(low) > inline {
            let _ = vm.heap.reserve_outside_exact(id, usize::from(low) - inline);
        }
    }
    Value::from_object(id)
}

/// Result of one `run_u32` invocation.
#[derive(Clone, Copy, Debug)]
pub enum RunStep {
    Return(Value),
    TierUpYield,
}

/// When the loop next leaves `run_u32`. V8 never replaces a running Wasm function, so a loop
/// that stopped yielding before the optimized code was ready would stay slow until it ends.
#[derive(Clone, Copy, Debug)]
pub struct TierUpState {
    pub threshold: u32,
    pub(crate) rounds: u32, // calls by built-ins that run in the loop
}

impl Default for TierUpState {
    fn default() -> Self {
        Self {
            threshold: TIER_UP_BACK_EDGES,
            rounds: 0,
        }
    }
}

impl TierUpState {
    #[inline]
    pub(crate) fn lengthen(&mut self) {
        self.threshold = self.threshold.saturating_mul(2).min(MAX_TIER_UP_INTERVAL);
    }
}

/// Copy result of a slow helper that may throw and unwind.
#[derive(Clone, Copy, Debug)]
pub(crate) enum OpResult {
    Value(Value),
    /// The loop continues in the top frame, wherever that is: at the handler of an exception,
    /// or at the start of an accessor.
    Caught,
    Unhandled,
}

/// Copy result of an extended opcode handler.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ExtOutcome {
    Continue,
    Pushed,
    Caught,
    Unhandled,
}

/// Copy result of an in-loop call attempt.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CallOutcome {
    Pushed,
    Value(Value),
    Caught,
    Unhandled,
}

/// Copy result of a frame return.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ReturnOutcome {
    Finished(Value),
    Invoked(Value),
    Resumed,
    /// The top frame continues in place after a round callback returned, without leaving the
    /// loop; `Opcode::Return` restarts it at its first instruction.
    Rewound,
    /// The top frame goes on, but in a new run of the interpreter. A built-in that calls a
    /// function many times has no jump back that could see to this.
    Yield,
}

/// Native function signature registered in the VM native table.
pub type NativeFnPtr =
    fn(&mut Vm, &mut dyn HostHooks<Vm>, Value, &[Value]) -> Result<Value, JsError>;

/// Native signature for builtins that share one function and select behavior by tag.
pub type MagicNativeFnPtr =
    fn(&mut Vm, &mut dyn HostHooks<Vm>, Value, &[Value], u16) -> Result<Value, JsError>;

fn magic_native_stub(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(JsError::new(
        ErrorKind::InternalError,
        "magic native function called directly",
    ))
}

/// Owned VM state for one isolate.
pub struct Vm {
    pub(crate) call_cache: call::CallCache,
    pub heap: Heap,
    pub atoms: AtomTable,
    pub(crate) pinned_atoms_end: usize,
    pub(crate) atoms_watermark: usize,
    pub(crate) chunks: ChunkArena,
    /// The embedder's store for evicted chunks. Without one, swapped code stays unavailable.
    code_store: Option<Arc<SharedCodeStore>>,
    pub(crate) lazy_store: crate::compiler::lazy_store::LazyStore,
    pub(crate) lazy_policy: crate::compiler::lazy_store::LazyPolicy,
    pub(crate) lazy_enabled: bool,
    pub(crate) lazy_compiled: u64,
    pub(crate) lazy_compiled_bytes: u64,
    // Raw BigInt limbs for long division, not GC roots.
    pub(crate) bigint_scratch: crate::builtins::bigint_div::DivisionScratch,
    pub(crate) scratch: ScratchPool,
    pub(crate) active_sort: Option<Box<crate::builtins::sort::machine::ActiveSort>>,
    pub(crate) active_replace: Option<Box<crate::vm::call::ActiveReplace>>,
    pub(crate) active_joins: smallvec::SmallVec<[ObjectId; 8]>,
    pub intrinsics: Intrinsics,
    pub(crate) atom_prototype: Atom,
    pub(crate) atom_constructor: Atom,
    pub(crate) atom_then: Atom,
    pub(crate) intact_promise_protocol: Option<(u64, ObjectId)>,
    pub(crate) array_iteration: iter::KnownIteration,
    pub(crate) regs: Vec<Value>,
    pub(crate) regs_limit: usize,
    pub(crate) parked_gen: iter::ParkedSlot,
    pub(crate) frames: Vec<CallFrame>,
    pub(crate) cold_frames: Vec<CallFrameCold>,
    pub(crate) cold_frames_free: Vec<u16>,
    pub(crate) handle_stack: Vec<Value>,
    // Module namespaces use the heap's longer-lived keep-alive list.
    // WeakRef and host cache roots expire together at a completed checkpoint.
    kept_targets: FxHashSet<Value>,
    job_epoch: u64,
    pub global_object: Option<ObjectId>,
    pub(crate) symbol_registry: Option<ObjectId>,
    pub globals: Vec<GlobalBinding>,
    pub global_index: GlobalIndex,
    /// Engine-internal globals (`__ks*`) are kept out of the global object and page lookup.
    pub(crate) hidden_globals: FxHashMap<Atom, Value>,
    /// Atoms of module slots and hidden traps, which no property write may reach.
    pub(crate) module_slot_bits: Vec<u64>,
    /// Atoms named by loaded modules, which their graph holds without visiting them.
    pub(crate) module_atoms: Vec<Atom>,
    pub(crate) source_tables: crate::builtins::error::stack::SourceTables,
    pub(crate) installing_builtins: bool,
    /// Mangled module binding atom -> (namespace global atom, export atom).
    pub live_globals: FxHashMap<Atom, (Atom, Atom)>,
    global_cache: global_cache::GlobalCache,
    pub(crate) open_upvals: Vec<OpenUpvalue>,
    pub(crate) open_upvals_top: u32,
    pub(crate) open_for_slot: Vec<Option<UpvalId>>,
    pub natives: Vec<NativeFn>,
    pub native_objects: Vec<Value>,
    pub host_roots: HostRoots,
    /// When on, a collection runs at every point a native call or value handoff can reach.
    pub(crate) gc_stress: bool,
    stress_collections: u64,
    /// Functions that many objects use, made on first use. A native function is never freed.
    #[cfg(feature = "intl")]
    pub(crate) shared_natives: Vec<(NativeFnPtr, Value)>,
    // Jobs belong to the realm, not to its replaceable Promise constructor.
    // A ring buffer reuses drained slots even when jobs continuously enqueue more.
    pub(crate) microtasks: alloc::collections::VecDeque<crate::builtins::promise::Job>,
    // Jobs accepted by the embedder's queue; its callback pops them in order.
    pub(crate) host_microtasks: alloc::collections::VecDeque<crate::builtins::promise::Job>,
    pub(crate) active_job: Option<crate::builtins::promise::Job>,
    pub(crate) skip_host_microtask: bool,
    pub(crate) await_suspend: u32,
    pub pending_error: Option<JsError>,
    pub pending_throw: Option<Value>,
    pub(crate) pending_rejection: Option<ObjectId>,
    pub(crate) pending_thrown_value: Option<Value>,
    pub(crate) pending_thrown_error: Option<JsError>,
    pub(crate) terminated: Option<TerminationReason>,
    pub(crate) termination_error: Option<JsError>,
    pub fuel: u64,
    pub(crate) work_remainder: u64,
    pub(crate) regex_work_remainder: u64,
    pub tier_up: TierUpState,
    pub(crate) native_depth: u32,
    pub(crate) stack_base: usize,
    pub(crate) stack_weight: u32,
    pub tier_up_yields: u32,
    pub(crate) proto_cache: ic::ProtoCache,
    name_lists: name_lists::NameLists,
    constructor_shapes: instance_of::ConstructorShapes,
    pub(crate) type_names: [Option<Value>; ops::TYPE_NAMES.len()],
    pub(crate) to_string_tags: [Option<Value>; 12],
    pub(crate) private_names: private_ops::PrivateNames,
    /// Whether proposal builtins and syntax are available in this realm.
    pub proposals: bool,
    /// Whether `Atomics.wait` may stop this thread. A window must not, but a worker may.
    pub can_block: bool,
    pub(crate) has_dynamic_binding: bool,
    pub(crate) suspended_exec_depth: u32,
}

const SCRATCH_KEEP_BYTES: usize = 64 * 1024;
const JSON_SCRATCH_KEEP_BYTES: usize = 4096;

/// Reusable temporary buffers owned by the VM. Callers `mem::take` one before use, so a
/// re-entrant JS call gets a fresh buffer instead of aliasing the active one.
#[derive(Default)]
pub(crate) struct ScratchPool {
    bytes: Vec<u8>,
    u16s: Vec<u16>,
    json_bytes: Vec<u8>,
}

impl ScratchPool {
    pub(crate) fn take_bytes(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.bytes)
    }

    pub(crate) fn put_bytes(&mut self, mut value: Vec<u8>) {
        if value.capacity() > SCRATCH_KEEP_BYTES {
            return;
        }
        value.clear();
        if value.capacity() > self.bytes.capacity() {
            self.bytes = value;
        }
    }

    // Keeps `len` so `JsonBuf` reuses initialized room without zero-filling on every call.
    // Separate from `bytes` so `JSON.parse` and `Array.join` cannot clear or oversize it.
    #[inline]
    pub(crate) fn take_json_bytes(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.json_bytes)
    }

    #[inline]
    pub(crate) fn put_json_bytes(&mut self, value: Vec<u8>) {
        if value.capacity() > JSON_SCRATCH_KEEP_BYTES {
            return;
        }
        if value.len() > self.json_bytes.len()
            || (value.len() == self.json_bytes.len()
                && value.capacity() > self.json_bytes.capacity())
        {
            self.json_bytes = value;
        }
    }

    pub(crate) fn take_u16(&mut self) -> Vec<u16> {
        core::mem::take(&mut self.u16s)
    }

    pub(crate) fn put_u16(&mut self, mut value: Vec<u16>) {
        if value.capacity().saturating_mul(2) > SCRATCH_KEEP_BYTES {
            return;
        }
        value.clear();
        if value.capacity() > self.u16s.capacity() {
            self.u16s = value;
        }
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    /// Creates an empty VM keyed by the instance hash seed.
    pub fn new() -> Self {
        Self::with_atom_seed(crate::hash::seed())
    }

    /// Re-keys the atom and string tables with the runtime instance hash seed.
    /// Fails loudly if a preinit image populated Map or Set tables under seed 0.
    pub fn rekey(&mut self) {
        let seed = crate::hash::seed();
        if self.heap.strings.seed() != seed {
            assert_eq!(
                self.heap.maps.live_len(),
                0,
                "preinit VM cannot rekey with live Map tables"
            );
            assert_eq!(
                self.heap.sets.live_len(),
                0,
                "preinit VM cannot rekey with live Set tables"
            );
        }
        self.atoms.set_seed(seed);
        self.heap.strings.set_seed(seed);
    }

    /// Creates an empty VM with an explicit hash seed (0 during build-time preinit).
    /// Defers reading runtime entropy until `rekey` runs on the instantiated realm.
    pub(crate) fn with_atom_seed(seed: u64) -> Self {
        Self {
            call_cache: call::CallCache::new(),
            heap: Heap::with_seed(seed),
            atoms: AtomTable::with_known_names_with_seed(seed),
            pinned_atoms_end: 0,
            atoms_watermark: 0,
            chunks: ChunkArena::new(),
            code_store: None,
            lazy_store: crate::compiler::lazy_store::LazyStore::default(),
            lazy_policy: crate::compiler::lazy_store::LazyPolicy::default(),
            lazy_enabled: false,
            lazy_compiled: 0,
            lazy_compiled_bytes: 0,
            bigint_scratch: crate::builtins::bigint_div::DivisionScratch::default(),
            scratch: ScratchPool::default(),
            active_sort: None,
            active_replace: None,
            active_joins: smallvec::SmallVec::new(),
            intrinsics: Intrinsics::default(),
            atom_prototype: Atom::PROTOTYPE,
            atom_constructor: Atom::CONSTRUCTOR,
            atom_then: Atom::THEN,
            intact_promise_protocol: None,
            array_iteration: None,
            regs: Vec::new(),
            regs_limit: 0,
            parked_gen: iter::ParkedSlot::empty(),
            frames: Vec::new(),
            cold_frames: Vec::new(),
            cold_frames_free: Vec::new(),
            handle_stack: Vec::new(),
            kept_targets: FxHashSet::default(),
            job_epoch: 0,
            global_object: None,
            symbol_registry: None,
            globals: Vec::new(),
            global_index: GlobalIndex::default(),
            hidden_globals: FxHashMap::default(),
            module_slot_bits: Vec::new(),
            module_atoms: Vec::new(),
            source_tables: Default::default(),
            installing_builtins: false,
            live_globals: FxHashMap::default(),
            global_cache: global_cache::GlobalCache::default(),
            open_upvals: Vec::new(),
            open_upvals_top: 0,
            open_for_slot: Vec::new(),
            natives: Vec::new(),
            native_objects: Vec::new(),
            host_roots: HostRoots::default(),
            gc_stress: false,
            stress_collections: 0,
            #[cfg(feature = "intl")]
            shared_natives: Vec::new(),
            microtasks: alloc::collections::VecDeque::new(),
            host_microtasks: alloc::collections::VecDeque::new(),
            active_job: None,
            skip_host_microtask: false,
            await_suspend: 0,
            pending_error: None,
            pending_throw: None,
            pending_rejection: None,
            pending_thrown_value: None,
            pending_thrown_error: None,
            terminated: None,
            termination_error: None,
            fuel: u64::MAX,
            work_remainder: 0,
            regex_work_remainder: 0,
            tier_up: TierUpState::default(),
            native_depth: 0,
            stack_base: 0,
            stack_weight: 0,
            tier_up_yields: 0,
            proto_cache: ic::ProtoCache::new(),
            name_lists: name_lists::NameLists::new(),
            constructor_shapes: instance_of::ConstructorShapes::default(),
            type_names: [None; ops::TYPE_NAMES.len()],
            to_string_tags: [None; 12],
            private_names: private_ops::PrivateNames::default(),
            proposals: false,
            can_block: true,
            has_dynamic_binding: false,
            suspended_exec_depth: 0,
        }
    }

    /// Interns a source identifier into an atom.
    pub fn intern(&mut self, name: &str) -> Atom {
        self.atoms.intern(name)
    }

    /// Registers a compiled chunk and returns its id. The caller can run it at any time, so it
    /// is never freed.
    pub fn register_chunk(&mut self, body: VerifiedChunkBody) -> ChunkId {
        let id = self.chunks.push(body);
        self.chunks.hold(id);
        id
    }

    /// Exposes the chunk arena read-only so embedders can inspect chunks without replacing it.
    /// Mutable arena operations stay behind `Vm` methods that preserve active-frame invariants.
    #[inline]
    pub fn chunks(&self) -> &ChunkArena {
        &self.chunks
    }

    /// Compiles a parsed script into this VM's arena without exposing mutable arena access.
    /// Delegates to `compiler::compile_script` with the VM's heap, atoms, and chunk arena.
    pub fn compile_script(
        &mut self,
        program: &crate::parser::ast::Program,
        allow_return: bool,
    ) -> Result<ChunkId, JsError> {
        crate::compiler::compile_script(
            program,
            &mut self.heap,
            &mut self.atoms,
            &mut self.chunks,
            allow_return,
        )
    }

    /// Compiles a parsed module into this VM's arena without exposing mutable arena access.
    /// Delegates to `compiler::compile_module` with the VM's heap, atoms, and chunk arena.
    pub fn compile_module(
        &mut self,
        program: &crate::parser::ast::Program,
    ) -> Result<ChunkId, JsError> {
        crate::compiler::compile_module(program, &mut self.heap, &mut self.atoms, &mut self.chunks)
    }

    fn register_native_entry(&mut self, native: NativeFn) -> Value {
        let index = self.natives.len() as u32;
        self.natives.push(native);
        let mut header = ObjHeader::new(ObjectKind::NativeFn);
        header.aux_u32 = index;
        header.proto = self.intrinsics.function_proto;
        header.flags |= crate::heap::FLAG_CALLABLE | crate::heap::FLAG_CTOR;
        let id = self.rooted_alloc_object(SlabClass::Class2, header);
        let value = Value::from_object(id);
        self.native_objects.push(value);
        value
    }

    /// Registers a native function and returns its callable object value.
    pub fn register_native(&mut self, name: Atom, func: NativeFnPtr) -> Value {
        let roots_results = !self.installing_builtins;
        self.register_native_entry(NativeFn {
            name,
            func,
            branded: None,
            has_state: false,
            magic: 0,
            magic_fn: None,
            roots_results,
        })
    }

    /// Registers a native function whose behavior is selected by a magic tag.
    pub fn register_magic_native(
        &mut self,
        name: Atom,
        magic_fn: MagicNativeFnPtr,
        magic: u16,
    ) -> Value {
        let roots_results = !self.installing_builtins;
        self.register_native_entry(NativeFn {
            name,
            func: magic_native_stub,
            branded: None,
            has_state: false,
            magic,
            magic_fn: Some(magic_fn),
            roots_results,
        })
    }

    /// Hosts can cache values through a microtask checkpoint, but not across it.
    /// Compare this epoch before reusing values retained by keep_for_job.
    pub fn job_epoch(&self) -> u64 {
        self.job_epoch
    }

    /// The value may be needed by another microtask in the same checkpoint.
    /// A set prevents repeated reads from accumulating duplicate roots.
    pub fn keep_for_job(&mut self, value: Value) {
        if value.is_gc_managed() {
            self.kept_targets.insert(value);
        }
    }

    /// Ends one job: expires per-job roots, including `keep_during_job` values, and bumps the
    /// epoch.
    pub(crate) fn end_job(&mut self) {
        self.kept_targets.clear();
        self.heap.clear_keep_during_job();
        self.job_epoch = self.job_epoch.wrapping_add(1);
    }

    /// Allocates a native V8 host object or callable host function wrapper.
    pub fn alloc_host_object(&mut self, handle: HostHandle, callable: bool) -> Value {
        let mut header = ObjHeader::new(ObjectKind::Host);
        header.payload = u64::from(handle.raw());
        if callable {
            header.shape = ShapeId::HOST_FN;
            header.flags |= crate::heap::FLAG_CALLABLE | crate::heap::FLAG_CTOR;
        } else {
            header.shape = ShapeId::HOST_OBJ;
        }
        let id = self.rooted_alloc_object(SlabClass::Class0, header);
        self.heap.external.add_wrapper();
        Value::from_object(id)
    }

    /// Allocates an ordinary object with `class` and template `shape`.
    pub fn alloc_plain_object(&mut self, class: SlabClass, shape: ShapeId) -> Value {
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = shape;
        let id = self.rooted_alloc_object(class, header);
        Value::from_object(id)
    }

    /// Allocates a 32-byte `Class0` wrapper with opaque embedder `payload`.
    /// The payload is never traced and is preserved across property transitions.
    pub fn alloc_dom_node(&mut self, payload: u64, proto: Option<ObjectId>) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::DomNode);
        header.payload = payload;
        header.proto = proto;
        let id = self.rooted_alloc_object(SlabClass::Class0, header);
        self.heap.external.add_dom_node();
        id
    }

    /// Returns the opaque embedder payload of `id` when it is a `DomNode`.
    /// Non-DOM objects return `None` without exposing kind-specific payloads.
    pub fn dom_node_payload(&self, id: ObjectId) -> Option<u64> {
        let header = self.heap.header(id);
        (header.kind == ObjectKind::DomNode).then_some(header.payload)
    }

    /// Returns the embedder aux word of `id` when it is a `DomNode`.
    /// Non-DOM objects return `None` so callers cannot misread other aux fields.
    pub fn dom_node_aux(&self, id: ObjectId) -> Option<u32> {
        let header = self.heap.header(id);
        (header.kind == ObjectKind::DomNode).then_some(header.aux_u32)
    }

    /// Writes the embedder aux word of `id` when it is a `DomNode`.
    /// Ignores other kinds and needs no write barrier since `aux_u32` is non-GC.
    pub fn set_dom_node_aux(&mut self, id: ObjectId, aux: u32) {
        let mut header = self.heap.header(id);
        if header.kind != ObjectKind::DomNode {
            return;
        }
        header.aux_u32 = aux;
        self.heap.set_header(id, &header);
    }

    /// Allocates an object cell after snapshotting VM roots for `gc_zeal`.
    #[inline]
    pub(crate) fn rooted_alloc_object(&mut self, class: SlabClass, header: ObjHeader) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        {
            let base = self.enter_roots();
            if let Some(proto) = header.proto {
                self.root_temp(Value::from_object(proto));
            }
            let id = self.heap.alloc_object(class, header);
            self.exit_roots(base);
            self.heap.root_host_allocation(Value::from_object(id));
            id
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            self.heap.alloc_object(class, header)
        }
    }

    /// Allocates an empty ordinary instance, rooting `proto` under `gc_zeal` and inlining
    /// the slab write on normal builds so hot constructor paths avoid `ObjHeader` stack frames.
    #[inline(always)]
    pub(crate) fn alloc_ordinary_empty(
        &mut self,
        class: SlabClass,
        proto: Option<ObjectId>,
    ) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        {
            let mut header = ObjHeader::new(ObjectKind::Ordinary);
            header.shape = ShapeId::EMPTY;
            header.proto = proto;
            self.rooted_alloc_object(class, header)
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            self.heap.alloc_ordinary_empty(class, proto)
        }
    }

    /// Opens a root frame holding a snapshot of all live VM roots.
    pub fn enter_roots(&mut self) -> usize {
        let base = self.heap.roots.push_frame();
        self.push_vm_roots();
        base
    }

    /// Closes the root frame opened by `enter_roots`.
    pub fn exit_roots(&mut self, base: usize) {
        self.heap.roots.pop_frame(base);
    }

    /// Roots a temporary value in the current heap root frame.
    pub fn root_temp(&mut self, value: Value) {
        self.heap.roots.push(value);
    }

    /// Roots the symbol of `atom` so page code cannot free its id before the atom is used.
    #[inline]
    pub(crate) fn root_atom(&mut self, atom: Atom) {
        let Some(symbol) = atom.symbol_id() else {
            return;
        };
        if symbol.is_gc_managed() && !is_private_atom(atom) {
            self.root_temp(Value::from_symbol(symbol));
        }
    }

    /// Runs `body` while `values` stay alive, for an embedder that holds them outside the heap.
    pub fn with_rooted<T>(
        &mut self,
        values: impl IntoIterator<Item = Value>,
        body: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let base = self.enter_roots();
        for value in values {
            self.root_temp(value);
        }
        let result = body(self);
        self.exit_roots(base);
        result
    }

    /// Opens a root frame for a host call, so values it receives stay alive until it returns.
    pub fn enter_host_roots(&mut self) -> usize {
        let base = self.enter_roots();
        self.heap.host_root_depth += 1;
        base
    }

    /// Closes the host root frame opened by `enter_host_roots`.
    pub fn exit_host_roots(&mut self, base: usize) {
        self.heap.host_root_depth = self.heap.host_root_depth.saturating_sub(1);
        self.exit_roots(base);
    }

    /// Roots `value` in the open host frame, if there is one.
    #[inline]
    pub fn keep_value(&mut self, value: Value) -> Value {
        if value.is_gc_managed() && self.heap.host_root_depth > 0 {
            self.root_temp(value);
        }
        value
    }

    /// Turns on the stress collector for tests.
    pub fn set_gc_stress(&mut self, on: bool) {
        self.gc_stress = on;
    }

    /// Runs a collection at a handoff point when stress mode is on; young and full alternate.
    pub fn stress_collect(&mut self, host: &mut dyn HostHooks<Vm>) {
        if !self.gc_stress || self.heap.host_root_depth == 0 {
            return;
        }
        self.stress_collections = self.stress_collections.wrapping_add(1);
        if self.stress_collections & 1 == 0 {
            let _ = self.collect_garbage(host);
        } else {
            let _ = self.collect_young(host);
        }
    }

    /// Fractional charges belong to one evaluation. A fresh entry must not inherit
    /// the tail of the previous entry's budget.
    pub fn reset_fuel(&mut self, fuel: u64) {
        if self.terminated == Some(TerminationReason::Poisoned) {
            return;
        }
        if matches!(self.terminated, Some(TerminationReason::FuelExhausted)) {
            self.terminated = None;
            self.termination_error = None;
        }
        if self.terminated.is_none() {
            self.fuel = fuel;
        }
        self.work_remainder = 0;
        self.regex_work_remainder = 0;
    }

    /// Allocates a cold-frame slot below the `u16::MAX` sentinel, reusing interior holes
    /// left by out-of-order pops so `cold_frames` stays bounded by active stack depth.
    pub(crate) fn alloc_cold_frame(
        &mut self,
        mut entry: CallFrameCold,
    ) -> Option<frame::ColdFrameId> {
        entry.occupied = true;
        while let Some(slot) = self.cold_frames_free.pop() {
            let idx = usize::from(slot);
            if let Some(cell) = self.cold_frames.get_mut(idx)
                && !cell.occupied
            {
                *cell = entry;
                return frame::ColdFrameId::new(slot);
            }
        }
        let next = u16::try_from(self.cold_frames.len()).ok()?;
        let id = frame::ColdFrameId::new(next)?;
        self.cold_frames.push(entry);
        Some(id)
    }

    /// Releases a cold-frame slot and trims trailing free entries or records the hole for reuse.
    pub(crate) fn free_cold_frame(&mut self, index: u16) {
        let idx = usize::from(index);
        if let Some(cell) = self.cold_frames.get_mut(idx) {
            *cell = CallFrameCold::new();
        } else {
            return;
        }
        while self.cold_frames.last().is_some_and(|cell| !cell.occupied) {
            self.cold_frames.pop();
        }
        if self.cold_frames.is_empty() {
            self.cold_frames_free.clear();
        } else if idx < self.cold_frames.len() {
            self.cold_frames_free.push(index);
        }
    }

    /// Returns whether this VM was poisoned by a Rust panic unwind.
    #[inline(always)]
    pub fn is_poisoned(&self) -> bool {
        self.terminated == Some(TerminationReason::Poisoned)
    }

    /// Permanently poisons the VM after an unwind so subsequent evaluations fail cleanly.
    #[cold]
    #[inline(never)]
    pub fn poison(&mut self) {
        let _ = self.terminate(
            TerminationReason::Poisoned,
            crate::error::error(ErrorKind::InternalError, POISONED_VM_MESSAGE),
        );
    }

    /// Enters an unwind-sensitive critical section. Dropping the guard without calling `disarm`
    /// marks the VM poisoned so corrupted state is never executed again.
    #[inline]
    pub fn begin_critical_section(&mut self) -> PoisonGuard<'_> {
        PoisonGuard::new(self)
    }

    /// Marks the VM fatally terminated with an uncatchable error that unwinds past all JS
    /// handlers (`try`/`catch`/`finally`, `async`, and `Promise`). Zeroes `fuel` so hot loops
    /// abort without an extra branch.
    #[cold]
    #[inline(never)]
    pub fn terminate(&mut self, reason: TerminationReason, error: JsError) -> JsError {
        if self.terminated.is_none() || reason == TerminationReason::Poisoned {
            self.terminated = Some(reason);
            self.termination_error = Some(error.clone());
        }
        let recorded = self.termination_error.clone().unwrap_or(error);
        if reason != TerminationReason::CrossingStack {
            self.fuel = 0;
            self.work_remainder = 0;
            self.regex_work_remainder = 0;
        }
        self.pending_error = None;
        self.pending_throw = None;
        self.clear_pending_thrown();
        recorded
    }

    /// Clears a crossing-stack termination after the custom element callback returns.
    pub fn clear_crossing_stack_termination(&mut self) {
        if self.terminated == Some(TerminationReason::CrossingStack) {
            self.terminated = None;
            self.termination_error = None;
        }
    }

    /// Returns whether execution stopped with termination, an engine error, or a thrown value.
    #[inline(always)]
    pub(crate) fn has_failure(&self) -> bool {
        self.is_terminated() || self.pending_error.is_some() || self.pending_throw.is_some()
    }

    /// Returns whether the VM is in an uncatchable terminated state.
    #[inline(always)]
    pub fn is_terminated(&self) -> bool {
        self.terminated.is_some()
    }

    /// Returns the active termination reason, if any.
    #[inline(always)]
    pub fn termination_reason(&self) -> Option<TerminationReason> {
        self.terminated
    }

    /// Returns the active termination error when the VM is terminated.
    #[inline(always)]
    pub(crate) fn terminated_error(&self) -> Option<JsError> {
        self.terminated?;
        Some(self.terminated_error_cold())
    }

    #[cold]
    #[inline(never)]
    fn terminated_error_cold(&self) -> JsError {
        if let Some(error) = &self.termination_error {
            return error.clone();
        }
        if self.terminated == Some(TerminationReason::Poisoned) {
            return crate::error::error(ErrorKind::InternalError, POISONED_VM_MESSAGE);
        }
        exception::fuel_error()
    }

    /// Checks whether the VM may run new JS/script work, refusing poisoned or terminated VMs
    /// and clearing stale fuel termination when the caller refilled `vm.fuel` directly.
    #[inline(always)]
    pub(crate) fn check_runnable(&mut self) -> Result<(), JsError> {
        if self.terminated.is_none() {
            return Ok(());
        }
        self.check_runnable_cold()
    }

    #[cold]
    #[inline(never)]
    fn check_runnable_cold(&mut self) -> Result<(), JsError> {
        if self.terminated == Some(TerminationReason::FuelExhausted)
            && self.fuel > 0
            && self.no_call_active()
        {
            self.terminated = None;
            self.termination_error = None;
            return Ok(());
        }
        Err(self.terminated_error_cold())
    }

    /// Remaining regex work units under the current fuel, or `u64::MAX` when unbounded.
    /// Shared with the cached ASCII path so both use one exact unit-to-step conversion.
    #[inline(always)]
    pub(crate) fn regex_work_budget(&self) -> u64 {
        regex_budget_of(self.fuel, self.regex_work_remainder)
    }

    /// Marks the fuel budget exhausted and returns the uncatchable loop-limit error.
    pub(crate) fn exhaust_fuel(&mut self) -> JsError {
        self.terminate(TerminationReason::FuelExhausted, exception::fuel_error())
    }

    /// Spends native work from the back-edge fuel and fails like an exhausted loop once it is
    /// gone, so builtins that loop in Rust stay under the same deterministic budget.
    pub(crate) fn charge_work(&mut self, units: u64) -> Result<(), JsError> {
        let fuel = self.fuel;
        if fuel == u64::MAX {
            return Ok(());
        }
        if units == 0 {
            return if fuel == 0 {
                Err(self.exhaust_fuel())
            } else {
                Ok(())
            };
        }
        let total = self.work_remainder.saturating_add(units);
        self.work_remainder = total % NATIVE_WORK_PER_STEP;
        self.fuel = fuel.saturating_sub(total / NATIVE_WORK_PER_STEP);
        if self.fuel == 0 {
            return Err(self.exhaust_fuel());
        }
        Ok(())
    }

    /// Charges `units` of native work inline without building a `JsError`.
    /// Returns `false` on fuel exhaustion without mutating `fuel` or `work_remainder`.
    #[inline(always)]
    pub(crate) fn try_charge_work(&mut self, units: u32) -> bool {
        let fuel = self.fuel;
        if units == 0 || fuel == u64::MAX {
            return true;
        }
        let total = self.work_remainder.wrapping_add(u64::from(units));
        let steps = total / NATIVE_WORK_PER_STEP;
        if fuel <= steps {
            return false;
        }
        self.fuel = fuel - steps;
        self.work_remainder = total & (NATIVE_WORK_PER_STEP - 1);
        true
    }

    /// Spends one full step of back-edge fuel without touching `work_remainder`.
    /// Promise jobs always pay `NATIVE_WORK_PER_STEP`, which leaves the remainder invariant.
    #[inline(always)]
    pub(crate) fn charge_one_step(&mut self) -> Result<(), JsError> {
        let fuel = self.fuel;
        if fuel == u64::MAX {
            return Ok(());
        }
        if fuel <= 1 {
            return Err(self.exhaust_fuel());
        }
        self.fuel = fuel - 1;
        Ok(())
    }

    /// Spends regex work from the back-edge fuel like native work, with its own unit scale.
    pub(crate) fn charge_regex_work(&mut self, units: u64) -> Result<(), JsError> {
        let fuel = self.fuel;
        if fuel == u64::MAX {
            return Ok(());
        }
        let total = self.regex_work_remainder.saturating_add(units);
        self.regex_work_remainder = total % REGEX_WORK_PER_STEP;
        self.fuel = fuel.saturating_sub(total / REGEX_WORK_PER_STEP);
        if self.fuel == 0 {
            return Err(self.exhaust_fuel());
        }
        Ok(())
    }
    /// Runs `f` with `value` rooted in its own heap root frame.
    pub(crate) fn with_root<T>(&mut self, value: Value, f: impl FnOnce(&mut Vm) -> T) -> T {
        let base = self.enter_roots();
        self.root_temp(value);
        let result = f(self);
        self.exit_roots(base);
        result
    }

    fn push_vm_roots(&mut self) {
        #[cfg(feature = "gc_zeal")]
        {
            let roots = self.collect_roots();
            for value in roots {
                self.heap.roots.push(value);
            }
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            let _ = self;
        }
    }

    /// Looks up a page global binding by atom.
    pub fn global_binding(&self, atom: Atom) -> Option<GlobalBinding> {
        let slot = self.global_index.get(atom)?;
        self.globals.get(slot as usize).copied()
    }

    /// Reads an engine-internal global. Page code can never see or change it.
    pub fn hidden_global(&self, atom: Atom) -> Option<Value> {
        self.hidden_globals.get(&atom).copied()
    }

    pub(crate) fn is_hidden_global_atom(&self, atom: Atom) -> bool {
        self.atoms
            .resolve(atom)
            .is_some_and(|name| name.starts_with("__ks") || name.starts_with("\0ks_"))
    }

    pub(crate) fn hidden_globals_allowed(&self) -> bool {
        self.installing_builtins
            || self
                .frames
                .last()
                .is_some_and(|frame| self.chunks.is_builtin(frame.chunk()))
    }

    /// Writes an engine-internal global. Page code can never see or change it.
    pub fn declare_hidden(&mut self, atom: Atom, value: Value) {
        self.hidden_globals.insert(atom, value);
    }

    /// Reads a global by its kind: engine-internal names are hidden, page names are bindings.
    pub fn global_value_of(&self, atom: Atom) -> Option<Value> {
        if self.is_hidden_global_atom(atom) {
            self.hidden_global(atom)
        } else {
            self.global_binding(atom).map(|binding| binding.value)
        }
    }

    /// Declares a global by its kind: engine-internal names are hidden, page names are bindings.
    pub fn declare_global_of(&mut self, atom: Atom, value: Value, defined: bool) {
        if self.is_hidden_global_atom(atom) {
            self.declare_hidden(atom, value);
        } else {
            self.declare_global(atom, value, defined);
        }
    }

    /// Marks an atom as an engine module slot or hidden trap key.
    pub(crate) fn mark_module_slot_atom(&mut self, atom: Atom) {
        if atom.is_symbol() {
            return;
        }
        let word = atom.0 as usize / 64;
        if self.module_slot_bits.len() <= word {
            self.module_slot_bits.resize(word + 1, 0);
        }
        self.module_slot_bits[word] |= 1u64 << (atom.0 % 64);
    }

    /// Whether `atom` is an engine module slot or hidden trap key.
    #[inline]
    pub(crate) fn is_module_slot_atom(&self, atom: Atom) -> bool {
        let word = atom.0 as usize / 64;
        self.module_slot_bits
            .get(word)
            .is_some_and(|bits| bits & (1u64 << (atom.0 % 64)) != 0)
    }

    /// Replaces the hidden engine globals and returns the previous map.
    pub fn replace_hidden_globals(
        &mut self,
        hidden: FxHashMap<Atom, Value>,
    ) -> FxHashMap<Atom, Value> {
        core::mem::replace(&mut self.hidden_globals, hidden)
    }

    /// Returns the top frame or `None` when no frame is active.
    #[inline]
    pub(crate) fn top_frame(&self) -> Option<&CallFrame> {
        self.frames.last()
    }

    /// Returns the source URL of the innermost active frame's chunk.
    pub(crate) fn active_source_url(&self) -> Option<&str> {
        let frame = self.frames.last()?;
        self.chunk_source_url(frame.chunk())
    }

    /// Returns the register base of the top frame.
    #[inline]
    pub(crate) fn top_reg_base(&self) -> usize {
        self.top_frame()
            .map_or(0, |frame| frame.reg_base() as usize)
    }

    /// Clears pending exception state.
    pub(crate) fn clear_pending(&mut self) {
        self.pending_error = None;
        self.pending_throw = None;
        self.clear_pending_thrown();
    }

    /// Records the JS value behind an error that crossed a Rust call boundary.
    pub fn record_thrown_value(&mut self, error: JsError, value: Value) {
        self.pending_thrown_error = Some(error);
        self.pending_thrown_value = Some(value);
    }

    /// Takes the preserved thrown value when `error` is its converted form.
    pub(crate) fn take_thrown_value(&mut self, error: &JsError) -> Option<Value> {
        let matched = self
            .pending_thrown_error
            .as_ref()
            .is_some_and(|pending| pending == error);
        self.pending_thrown_error = None;
        if matched {
            self.pending_thrown_value.take()
        } else {
            self.pending_thrown_value = None;
            None
        }
    }

    /// Drops any JS thrown value preserved across a Rust call boundary.
    #[inline]
    pub(crate) fn clear_pending_thrown(&mut self) {
        self.pending_thrown_error = None;
        self.pending_thrown_value = None;
    }

    /// Takes the pending engine error, if any.
    pub fn take_pending_error(&mut self) -> Option<JsError> {
        self.pending_error.take()
    }
}

/// RAII guard that poisons a `Vm` if dropped while armed (for example during a Rust unwind).
pub struct PoisonGuard<'a> {
    vm: &'a mut Vm,
    armed: bool,
}

impl<'a> PoisonGuard<'a> {
    #[inline]
    pub fn new(vm: &'a mut Vm) -> Self {
        Self { vm, armed: true }
    }

    #[inline]
    pub fn vm(&mut self) -> &mut Vm {
        self.vm
    }

    /// Disarms the guard after the critical section completes cleanly.
    #[inline]
    pub fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for PoisonGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.vm.poison();
        }
    }
}

pub(crate) fn make_closure_value(vm: &mut Vm, chunk: ChunkId) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= crate::heap::FLAG_CALLABLE;
    header.payload = call::closure_payload(0, Some(chunk));
    vm.rooted_alloc_object(SlabClass::Class0, header)
}

#[cfg(test)]
mod page_semantics_tests;
#[cfg(test)]
mod safety_tests;
#[cfg(test)]
mod exotic_dict_tests;
#[cfg(test)]
mod security_budget_tests;
#[cfg(test)]
mod dom_node_tests;
