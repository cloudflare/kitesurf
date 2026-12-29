// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim register VM: state, execution entrypoints, roots, and tier-up trampoline.

mod call;
mod call_cold;
mod clone;
pub(crate) mod call_text;
    collect_js_iterator, fast_prototype, find_plain, mark_shortcuts, raise_regexp_error,
    replace_in_loop, resolve_bound_new_target, sort_in_loop, trivial_sub_comparator,
};
pub(crate) use call_cold::BOUND_CHUNK_FLAG;
pub(crate) use call_cold::construct_value as construct_value_inner;
pub(crate) use call_cold::context_new_target;
pub(crate) use call_cold::mark_new_target_prototype_read;
pub(crate) mod ext;
pub(crate) use ext::define_on_window;
pub use ext::is_language_global;
pub(crate) use ext::sync_global_definition;
mod code_store;
pub use code_store::SharedCodeStore;
mod dispatch;
mod dispatch_cold;
pub(crate) mod eval_scope;
mod exception;
mod frame;
pub use global_cache::{GlobalBinding, GlobalIndex};
mod host_roots;
pub use host_roots::HostRoots;
mod ic;
mod ic_cold;
mod inherited_set;
mod iter;
pub(crate) mod known_error;
pub(crate) mod property_errors;
pub use iter::plain_array_items;
    array_species_intact, arrays_are_intact, collect_plain, is_plain_map, is_plain_set, new_array,
pub(crate) mod lazy;
pub(crate) mod ops;
pub(crate) mod arguments;
mod private_ops;
mod prop_policy;
pub(crate) mod property;
pub(crate) mod property_cold;
mod reclaim;
mod reflect_api;
mod stack_guard;
mod super_construct;
pub(crate) use stack_guard::{NativeCallGuard, StackWeightGuard};
mod wide_ops;
#[cfg(test)]
mod stack_limit_tests;
#[cfg(test)]
mod tests;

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
    async_generator_next, async_generator_return, async_generator_throw, resume_async_fn,
    resume_async_generator, step_property,
pub use reflect_api::{
    define_own_property, delete_element, has_element, is_extensible, own_property_keys,
    prevent_extensions,
};
pub use upvalue::OpenUpvalue;

/// Returns whether `value` is callable through the canonical property helper.
pub fn is_callable(vm: &Vm, value: Value) -> bool {
    is_callable_inner(vm, value)
}

pub(crate) fn is_callable_inner(vm: &Vm, value: Value) -> bool {
    crate::builtins::proxy::is_callable_value(vm, value)
}



use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError, TerminationReason};
use crate::host::{HostHandle, HostHooks};
use crate::realm::Intrinsics;

/// Back-edge count before the first tier-up yield.
pub const TIER_UP_BACK_EDGES: u32 = 4096;
/// Maximum dense element slots materialized by array length growth.
pub(crate) const MAX_DENSE_ARRAY_LEN: u32 = crate::builtins::MAX_DENSE_ARRAY_LEN;
    "RuntimeLimitError: reached the maximum number of iteration loops on this execution";
pub const POISONED_VM_MESSAGE: &str = "VM instance is poisoned after an internal panic";
/// Regex work units per fuel step: matching charges loops, backtracks, and scanned input.
pub(crate) const REGEX_WORK_PER_STEP: u64 = 2;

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
        let id = vm
            .heap
            .alloc_ordinary_empty_fast(class, vm.intrinsics.object_proto);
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
    Value::from_object(id)
}

/// Result of one `run_u32` invocation.
#[derive(Clone, Copy, Debug)]
pub enum RunStep {
    Return(Value),
    TierUpYield,
}

#[derive(Clone, Copy, Debug)]
pub struct TierUpState {
    pub threshold: u32,
}

impl Default for TierUpState {
    fn default() -> Self {
        Self {
            threshold: TIER_UP_BACK_EDGES,
        }
    }
}

impl TierUpState {
    #[inline]
    }
}

/// Copy result of a slow helper that may throw and unwind.
#[derive(Clone, Copy, Debug)]
pub(crate) enum OpResult {
    Value(Value),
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
    pub heap: Heap,
    pub atoms: AtomTable,
    pub(crate) pinned_atoms_end: usize,
    pub(crate) atoms_watermark: usize,
    /// The embedder's store for evicted chunks. Without one, swapped code stays unavailable.
    code_store: Option<Arc<SharedCodeStore>>,
    pub(crate) lazy_policy: crate::compiler::lazy_store::LazyPolicy,
    pub(crate) lazy_enabled: bool,
    pub(crate) lazy_compiled: u64,
    pub(crate) lazy_compiled_bytes: u64,
    // Raw BigInt limbs for long division, not GC roots.
    pub(crate) bigint_scratch: crate::builtins::bigint_div::DivisionScratch,
    pub(crate) scratch: ScratchPool,
    pub(crate) active_joins: smallvec::SmallVec<[ObjectId; 8]>,
    pub intrinsics: Intrinsics,
    pub(crate) atom_prototype: Atom,
    pub(crate) cold_frames_free: Vec<u16>,
    pub global_object: Option<ObjectId>,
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
    pub natives: Vec<NativeFn>,
    pub native_objects: Vec<Value>,
    pub host_roots: HostRoots,
    /// Functions that many objects use, made on first use. A native function is never freed.
    #[cfg(feature = "intl")]
    pub(crate) shared_natives: Vec<(NativeFnPtr, Value)>,
    // Jobs accepted by the embedder's queue; its callback pops them in order.
    pub(crate) skip_host_microtask: bool,
    pub pending_error: Option<JsError>,
    pub pending_throw: Option<Value>,
    pub(crate) pending_thrown_value: Option<Value>,
    pub(crate) pending_thrown_error: Option<JsError>,
    pub(crate) terminated: Option<TerminationReason>,
    pub(crate) termination_error: Option<JsError>,
    pub fuel: u64,
    pub tier_up: TierUpState,
    pub(crate) native_depth: u32,
    pub(crate) stack_base: usize,
    pub(crate) stack_weight: u32,
    pub tier_up_yields: u32,
    /// Whether proposal builtins and syntax are available in this realm.
    pub proposals: bool,
}

const SCRATCH_KEEP_BYTES: usize = 64 * 1024;

/// Reusable temporary buffers owned by the VM. Callers `mem::take` one before use, so a
/// re-entrant JS call gets a fresh buffer instead of aliasing the active one.
#[derive(Default)]
pub(crate) struct ScratchPool {
    bytes: Vec<u8>,
    u16s: Vec<u16>,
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

    pub fn rekey(&mut self) {
    }

    pub(crate) fn with_atom_seed(seed: u64) -> Self {
        Self {
            atoms: AtomTable::with_known_names_with_seed(seed),
            pinned_atoms_end: 0,
            atoms_watermark: 0,
            chunks: ChunkArena::new(),
            code_store: None,
            lazy_policy: crate::compiler::lazy_store::LazyPolicy::default(),
            lazy_enabled: false,
            lazy_compiled: 0,
            lazy_compiled_bytes: 0,
            bigint_scratch: crate::builtins::bigint_div::DivisionScratch::default(),
            scratch: ScratchPool::default(),
            intrinsics: Intrinsics::default(),
            regs: Vec::new(),
            frames: Vec::new(),
            cold_frames: Vec::new(),
            cold_frames_free: Vec::new(),
            handle_stack: Vec::new(),
            global_object: None,
            globals: Vec::new(),
            global_index: GlobalIndex::default(),
            hidden_globals: FxHashMap::default(),
            module_slot_bits: Vec::new(),
            module_atoms: Vec::new(),
            source_tables: Default::default(),
            installing_builtins: false,
            live_globals: FxHashMap::default(),
            open_upvals: Vec::new(),
            open_upvals_top: 0,
            natives: Vec::new(),
            native_objects: Vec::new(),
            host_roots: HostRoots::default(),
            #[cfg(feature = "intl")]
            shared_natives: Vec::new(),
            skip_host_microtask: false,
            pending_error: None,
            pending_throw: None,
            pending_thrown_value: None,
            pending_thrown_error: None,
            terminated: None,
            termination_error: None,
            fuel: u64::MAX,
            regex_work_remainder: 0,
            tier_up: TierUpState::default(),
            native_depth: 0,
            stack_base: 0,
            stack_weight: 0,
            tier_up_yields: 0,
            proposals: false,
        }
    }

    /// Interns a source identifier into an atom.
    pub fn intern(&mut self, name: &str) -> Atom {
        self.atoms.intern(name)
    }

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
        self.register_native_entry(NativeFn {
            name,
            func,
            branded: None,
            has_state: false,
            magic: 0,
            magic_fn: None,
        })
    }

    /// Registers a native function whose behavior is selected by a magic tag.
    pub fn register_magic_native(
        &mut self,
        name: Atom,
        magic_fn: MagicNativeFnPtr,
        magic: u16,
    ) -> Value {
        self.register_native_entry(NativeFn {
            name,
            func: magic_native_stub,
            branded: None,
            has_state: false,
            magic,
            magic_fn: Some(magic_fn),
        })
    }

    /// Ends one job: expires per-job roots, including `keep_during_job` values, and bumps the
    /// epoch.
        self.heap.clear_keep_during_job();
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
        Value::from_object(id)
    }

    /// Allocates an ordinary object with `class` and template `shape`.
    pub fn alloc_plain_object(&mut self, class: SlabClass, shape: ShapeId) -> Value {
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = shape;
        let id = self.rooted_alloc_object(class, header);
        Value::from_object(id)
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
            id
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            self.heap.alloc_object(class, header)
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
    pub(crate) fn regex_work_budget(&self) -> u64 {
    }

    /// Marks the fuel budget exhausted and returns the uncatchable loop-limit error.
    pub(crate) fn exhaust_fuel(&mut self) -> JsError {
        self.terminate(TerminationReason::FuelExhausted, exception::fuel_error())
        let fuel = self.fuel;
        if fuel == u64::MAX {
        if units == 0 {
            return if fuel == 0 {
                Err(self.exhaust_fuel())
            } else {
                Ok(())
            };
        }
        self.fuel = fuel.saturating_sub(total / NATIVE_WORK_PER_STEP);
            return Err(self.exhaust_fuel());
        let fuel = self.fuel;
        if fuel == u64::MAX {
        if fuel <= 1 {
            return Err(self.exhaust_fuel());
        self.fuel = fuel - 1;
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
    }

    /// Writes an engine-internal global. Page code can never see or change it.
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
    }

    /// Returns the top frame or `None` when no frame is active.
    #[inline]
    pub(crate) fn top_frame(&self) -> Option<&CallFrame> {
        self.frames.last()
    }

    /// Returns the source URL of the innermost active frame's chunk.
    pub(crate) fn active_source_url(&self) -> Option<&str> {
        let frame = self.frames.last()?;
    }

    /// Returns the register base of the top frame.
    #[inline]
    pub(crate) fn top_reg_base(&self) -> usize {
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
}

#[cfg(test)]
mod safety_tests;
#[cfg(test)]
mod exotic_dict_tests;
#[cfg(test)]
mod security_budget_tests;
