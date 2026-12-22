// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim register VM: state, execution entrypoints, roots, and tier-up trampoline.

mod call;
mod call_cold;
pub(crate) use call_cold::construct_value as construct_value_inner;
pub(crate) use call_cold::context_new_target;
pub(crate) use call_cold::mark_new_target_prototype_read;
pub(crate) use call_cold::is_private_atom;
mod cold_ops;
mod dispatch;
mod dispatch_cold;
pub(crate) mod eval_scope;
mod exception;
mod fast_ops;
mod frame;
mod global_cache;
mod host_class;
mod ic;
mod ic_cold;
mod inherited_set;
mod iter;
pub(crate) mod ops;
pub(crate) mod arguments;
mod private_ops;
mod property;
pub(crate) mod property_cold;
mod reclaim;
mod reflect_api;
mod upvalue;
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
pub(crate) use property::typed_array_get;
pub use reflect_api::{
    define_own_property, delete_element, has_element, is_extensible, own_property_keys,
    prevent_extensions,
};
pub use host_class::{HostClassIds, NativeFn, host_class_names};
pub(crate) use host_class::{host_date_time, install as install_host_classes};
pub use upvalue::OpenUpvalue;
pub(crate) use upvalue::{materialize_closure_meta, observe_closure_meta};

/// Returns whether `value` is callable through the canonical property helper.
pub fn is_callable(vm: &Vm, value: Value) -> bool {
    is_callable_inner(vm, value)
}

/// Follows a Proxy chain iteratively up to `MAX_PROXY_HOPS`.
pub(crate) fn unwrap_proxy(vm: &Vm, value: Value) -> Option<ObjHeader> {
    let mut current = value;
    for _ in 0..MAX_PROXY_HOPS {
        let id = current.as_object()?;
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Proxy {
            return Some(header);
        }
        let data = vm.heap.proxies.get_raw(header.payload as u32)?;
        if data.revoked {
            return None;
        }
        current = data.target;
    }
    None
}

pub(crate) fn is_callable_inner(vm: &Vm, value: Value) -> bool {
    let Some(header) = unwrap_proxy(vm, value) else {
        return false;
    };
    matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn)
        || (header.kind == ObjectKind::Host && header.flags & crate::heap::FLAG_CALLABLE != 0)
}

use core::panic::AssertUnwindSafe;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::{ChunkArena, ChunkBody, ExtOp, Opcode, encode_abx};
use crate::error::JsError;
use crate::gc::GcStats;
use crate::heap::{ClosureData, Heap, ObjectKind, ObjHeader, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::realm::Intrinsics;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

/// Back-edge count before the first tier-up yield.
pub const TIER_UP_BACK_EDGES: u32 = 4096;
/// Largest number of back-edges between two tier-up yields, once the interval stops doubling.
pub const MAX_TIER_UP_INTERVAL: u32 = 65_536;
/// Maximum Proxy hops followed by one iterative property or callability walk.
pub(crate) const MAX_PROXY_HOPS: usize = 1024;
/// Maximum dense element slots materialized by array length growth.
pub(crate) const MAX_DENSE_ARRAY_LEN: u32 = 65_536;
/// Maximum nested native or Rust-entry calls before `RangeError`.
pub(crate) const MAX_NATIVE_DEPTH: u32 = 512;
/// Estimated Rust shadow stack plus V8 stack bytes before `RangeError`. Both are about 1 MiB in a
/// Worker. Native frames are larger, and native threads have at least 2 MiB.
pub(crate) const STACK_BUDGET: usize = if cfg!(target_arch = "wasm32") {
    660 * 1024
} else {
    1536 * 1024
};
pub const FUEL_EXHAUSTED_MESSAGE: &str =
    "RuntimeLimitError: reached the maximum number of iteration loops on this execution";
/// Native work units per fuel step: one dense element or string code unit is a unit, and an
/// element access through the property protocol (`ELEMENT_ACCESS_WORK`) is a quarter step.
pub(crate) const NATIVE_WORK_PER_STEP: u64 = 32;
pub(crate) const ELEMENT_ACCESS_WORK: u64 = 8;

/// Encodes a two-word `Opcode::Ext` instruction matching the compiler emitter.
pub fn encode_ext(op: ExtOp, arg0: u16, payload: u32) -> [u32; 2] {
    [encode_abx(Opcode::Ext, op as u8, arg0), payload]
}

/// Encodes a `NewObject` immediate from a slab class and template shape.
pub fn encode_new_object(class: SlabClass, shape: ShapeId) -> u16 {
    ((class as u16) << 14) | (shape.0 as u16 & 0x3FFF)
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

pub(crate) fn new_object(vm: &mut Vm, bx: u16) -> OpResult {
    let class = SlabClass::from_u8((bx >> 14) as u8).unwrap_or(SlabClass::Class0);
    let shape = ShapeId(u32::from(bx & 0x3FFF));
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = shape;
    header.proto = vm.intrinsics.object_proto;
    let id = vm.rooted_alloc_object(class, header);
    OpResult::Value(Value::from_object(id))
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
    pub(crate) fn lengthen(&mut self) {
        self.threshold = self.threshold.saturating_mul(2).min(MAX_TIER_UP_INTERVAL);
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

/// One global environment binding.
#[derive(Clone, Copy, Debug)]
pub struct GlobalBinding {
    pub atom: Atom,
    pub value: Value,
    pub defined: bool,
}

/// Owned VM state for one isolate.
#[derive(Clone)]
pub struct Vm {
    pub heap: Heap,
    pub atoms: AtomTable,
    pub(crate) pinned_atoms_end: usize,
    pub(crate) atoms_watermark: usize,
    pub chunks: ChunkArena,
    pub intrinsics: Intrinsics,
    pub(crate) atom_prototype: Atom,
    pub regs: Vec<Value>,
    pub frames: Vec<CallFrame>,
    pub cold_frames: Vec<CallFrameCold>,
    pub handle_stack: Vec<Value>,
    // Module namespaces use the heap's longer-lived keep-alive list.
    // WeakRef and host cache roots expire together at a completed checkpoint.
    kept_targets: FxHashSet<Value>,
    job_epoch: u64,
    pub global_object: Option<ObjectId>,
    pub globals: Vec<GlobalBinding>,
    pub global_index: FxHashMap<Atom, u32>,
    /// Engine-internal globals (`__ks*`) are kept out of the global object and page lookup.
    pub(crate) hidden_globals: FxHashMap<Atom, Value>,
    pub(crate) installing_builtins: bool,
    /// Mangled module binding atom -> (namespace global atom, export atom).
    pub live_globals: FxHashMap<Atom, (Atom, Atom)>,
    global_cache: global_cache::GlobalCache,
    pub open_upvals: Vec<OpenUpvalue>,
    pub open_upvals_top: u32,
    pub open_by_upval: Vec<u32>,
    pub natives: Vec<NativeFn>,
    pub native_objects: Vec<Value>,
    // Jobs belong to the realm, not to its replaceable Promise constructor.
    // A ring buffer reuses drained slots even when jobs continuously enqueue more.
    pub(crate) microtasks: std::collections::VecDeque<Value>,
    // Jobs accepted by the embedder's queue; its callback pops them in order.
    pub(crate) host_microtasks: std::collections::VecDeque<Value>,
    pub pending_error: Option<JsError>,
    pub pending_throw: Option<Value>,
    pub(crate) pending_thrown_value: Option<Value>,
    pub(crate) pending_thrown_error: Option<JsError>,
    pub fuel: u64,
    work_remainder: u64,
    pub tier_up: TierUpState,
    pub active_frames: u32,
    pub(crate) native_depth: u32,
    pub(crate) stack_base: usize,
    pub(crate) stack_weight: u32,
    pub tier_up_yields: u32,
    pub(crate) iterators: Vec<Option<iter::IteratorState>>,
    pub(crate) proto_cache: ic::ProtoCache,
    pub(crate) next_private_key: u32,
    /// Whether proposal builtins and syntax are available in this realm.
    pub proposals: bool,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    /// Creates an empty VM.
    pub fn new() -> Self {
        let mut atoms = AtomTable::new();
        let atom_prototype = atoms.intern("prototype");
        Self {
            heap: Heap::new(),
            atoms,
            pinned_atoms_end: 0,
            atoms_watermark: 0,
            chunks: ChunkArena::new(),
            intrinsics: Intrinsics::default(),
            atom_prototype,
            regs: Vec::new(),
            frames: Vec::new(),
            cold_frames: Vec::new(),
            handle_stack: Vec::new(),
            kept_targets: FxHashSet::default(),
            job_epoch: 0,
            global_object: None,
            globals: Vec::new(),
            global_index: FxHashMap::default(),
            hidden_globals: FxHashMap::default(),
            installing_builtins: false,
            live_globals: FxHashMap::default(),
            global_cache: global_cache::GlobalCache::default(),
            open_upvals: Vec::new(),
            open_upvals_top: 0,
            open_by_upval: Vec::new(),
            natives: Vec::new(),
            native_objects: Vec::new(),
            microtasks: std::collections::VecDeque::new(),
            host_microtasks: std::collections::VecDeque::new(),
            pending_error: None,
            pending_throw: None,
            pending_thrown_value: None,
            pending_thrown_error: None,
            fuel: u64::MAX,
            work_remainder: 0,
            tier_up: TierUpState::default(),
            active_frames: 0,
            native_depth: 0,
            stack_base: 0,
            stack_weight: 0,
            tier_up_yields: 0,
            iterators: Vec::new(),
            proto_cache: ic::ProtoCache::new(),
            next_private_key: 1,
            proposals: false,
        }
    }

    /// Interns a source identifier into an atom.
    pub fn intern(&mut self, name: &str) -> Atom {
        self.atoms.intern(name)
    }

    /// Registers a compiled chunk and returns its id.
    pub fn register_chunk(&mut self, body: ChunkBody) -> ChunkId {
        self.chunks.push(body)
    }

    /// Registers a native function and returns its callable object value.
    pub fn register_native(&mut self, name: Atom, func: NativeFnPtr) -> Value {
        let index = self.natives.len() as u32;
        self.natives.push(NativeFn {
            name,
            func,
            branded: None,
        });
        let mut header = ObjHeader::new(ObjectKind::NativeFn);
        header.aux_u32 = index;
        header.proto = self.intrinsics.function_proto;
        header.flags |= crate::heap::FLAG_CALLABLE | crate::heap::FLAG_CTOR;
        let id = self.rooted_alloc_object(SlabClass::Class2, header);
        let value = Value::from_object(id);
        self.native_objects.push(value);
        value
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

    pub(crate) fn end_job(&mut self) {
        self.kept_targets.clear();
        self.job_epoch = self.job_epoch.wrapping_add(1);
    }

    /// Queues a microtask accepted by the embedder's own queue.
    pub fn push_host_microtask(&mut self, job: Value) {
        self.host_microtasks.push_back(job);
    }

    /// Pops the oldest accepted microtask for the embedder callback to run.
    pub fn pop_host_microtask(&mut self) -> Option<Value> {
        let job = self.host_microtasks.pop_front();
        if self.host_microtasks.is_empty() && self.host_microtasks.capacity() > 1024 {
            self.host_microtasks.shrink_to_fit();
        }
        job
    }

    /// Drops the newest accepted job when the embedder could not schedule it.
    pub fn drop_last_host_microtask(&mut self, job: Value) {
        if self
            .host_microtasks
            .back()
            .is_some_and(|queued| queued.to_bits() == job.to_bits())
        {
            self.host_microtasks.pop_back();
        }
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
    pub(crate) fn enter_roots(&mut self) -> usize {
        let base = self.heap.roots.push_frame();
        self.push_vm_roots();
        base
    }

    /// Closes the root frame opened by `enter_roots`.
    pub(crate) fn exit_roots(&mut self, base: usize) {
        self.heap.roots.pop_frame(base);
    }

    /// Roots a temporary value in the current heap root frame.
    pub(crate) fn root_temp(&mut self, value: Value) {
        self.heap.roots.push(value);
    }

    /// Fractional charges belong to one evaluation. A fresh entry must not inherit
    /// the tail of the previous entry's budget.
    pub fn reset_fuel(&mut self, fuel: u64) {
        self.fuel = fuel;
        self.work_remainder = 0;
    }

    /// Spends native work from the back-edge fuel and fails like an exhausted loop once it is
    /// gone, so builtins that loop in Rust stay under the same deterministic budget.
    pub(crate) fn charge_work(&mut self, units: u64) -> Result<(), JsError> {
        if self.fuel == u64::MAX {
            return Ok(());
        }
        let total = self.work_remainder.saturating_add(units);
        self.work_remainder = total % NATIVE_WORK_PER_STEP;
        self.fuel = self.fuel.saturating_sub(total / NATIVE_WORK_PER_STEP);
        if self.fuel == 0 {
            return Err(exception::fuel_error());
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

    fn visit_roots(&self, visit: &mut impl FnMut(Value)) {
        for &value in &self.regs {
            visit(value);
        }
        for frame in &self.frames {
            visit(Value::from_object(frame.closure));
        }
        for &value in self.handle_stack.iter().chain(&self.kept_targets) {
            visit(value);
        }
        for cold in &self.cold_frames {
            visit(cold.new_target);
            if let Some(id) = cold.arguments_obj {
                visit(Value::from_object(id));
            }
            if let Some(id) = cold.dynamic_env {
                visit(Value::from_object(id));
            }
            if let Some(PendingCompletion::Throw(value) | PendingCompletion::Return(value)) =
                &cold.pending_completion
            {
                visit(*value);
            }
        }
        if let Some(value) = self.pending_thrown_value {
            visit(value);
        }
        if let Some(value) = self.pending_throw {
            visit(value);
        }
        if let Some(global) = self.global_object {
            visit(Value::from_object(global));
        }
        for binding in &self.globals {
            visit(binding.value);
        }
        for &value in self.hidden_globals.values() {
            visit(value);
        }
        for &value in self
            .native_objects
            .iter()
            .chain(&self.microtasks)
            .chain(&self.host_microtasks)
        {
            visit(value);
        }
        for upvalue in &self.open_upvals {
            if let Some(&value) = self.regs.get(upvalue.slot as usize) {
                visit(value);
            }
        }
        for id in [
            self.intrinsics.object_proto,
            self.intrinsics.function_proto,
            self.intrinsics.array_proto,
            self.intrinsics.string_proto,
            self.intrinsics.number_proto,
            self.intrinsics.boolean_proto,
            self.intrinsics.error_proto,
            self.intrinsics.type_error_proto,
            self.intrinsics.range_error_proto,
            self.intrinsics.reference_error_proto,
            self.intrinsics.syntax_error_proto,
            self.intrinsics.eval_error_proto,
            self.intrinsics.uri_error_proto,
            self.intrinsics.regexp_proto,
            self.intrinsics.bigint_proto,
            self.intrinsics.array_buffer_proto,
            self.intrinsics.typed_array_proto,
            self.intrinsics.uint8_array_proto,
            self.intrinsics.uint32_array_proto,
            self.intrinsics.int32_array_proto,
            self.intrinsics.float64_array_proto,
            self.intrinsics.data_view_proto,
        ]
        .into_iter()
        .chain(self.intrinsics.host_classes.into_iter().flatten())
        .flatten()
        {
            visit(Value::from_object(id));
        }
        self.chunks.visit_constants(visit);
    }

    /// Collects all VM roots for an explicit GC pass.
    pub fn collect_roots(&self) -> Vec<Value> {
        let mut roots = Vec::with_capacity(
            self.regs.len() + self.frames.len() + self.handle_stack.len() + self.globals.len(),
        );
        self.visit_roots(&mut |value| roots.push(value));
        roots
    }

    /// Runs a full mark-sweep collection rooted at VM state.
    pub fn collect_garbage(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        let roots = self.collect_roots();
        crate::gc::collect(&mut self.heap, &roots, host)
    }

    /// Creates or updates a global binding.
    pub fn declare_global(&mut self, atom: Atom, value: Value, defined: bool) {
        if self.is_hidden_global_atom(atom) {
            self.hidden_globals.insert(atom, value);
            return;
        }
        if let Some(&slot) = self.global_index.get(&atom) {
            let binding = &mut self.globals[slot as usize];
            binding.value = value;
            binding.defined = defined;
            return;
        }
        let slot = self.globals.len() as u32;
        self.globals.push(GlobalBinding {
            atom,
            value,
            defined,
        });
        self.global_index.insert(atom, slot);
    }

    /// Looks up a global binding by atom.
    pub fn global_binding(&self, atom: Atom) -> Option<GlobalBinding> {
        if let Some(&slot) = self.global_index.get(&atom)
            && let Some(binding) = self.globals.get(slot as usize)
        {
            return Some(*binding);
        }
        self.hidden_globals.get(&atom).map(|&value| GlobalBinding {
            atom,
            value,
            defined: true,
        })
    }

    /// Removes a temporary bootstrap global binding.
    pub(crate) fn remove_global(&mut self, atom: Atom) {
        self.hidden_globals.remove(&atom);
        if let Some(slot) = self.global_index.remove(&atom)
            && let Some(binding) = self.globals.get_mut(slot as usize)
        {
            binding.value = Value::UNDEFINED;
            binding.defined = false;
        }
    }

    pub(crate) fn is_hidden_global_atom(&self, atom: Atom) -> bool {
        self.atoms
            .resolve(atom)
            .is_some_and(|name| name.starts_with("__ks"))
    }

    pub(crate) fn hidden_globals_allowed(&self) -> bool {
        self.installing_builtins
            || self
                .frames
                .last()
                .is_some_and(|frame| self.chunks.is_builtin(frame.chunk))
    }

    pub(crate) fn declare_hidden(&mut self, atom: Atom, value: Value) {
        self.hidden_globals.insert(atom, value);
    }

    /// Replaces the hidden engine globals and returns the previous map.
    pub fn replace_hidden_globals(
        &mut self,
        hidden: FxHashMap<Atom, Value>,
    ) -> FxHashMap<Atom, Value> {
        std::mem::replace(&mut self.hidden_globals, hidden)
    }

    /// Parses, compiles, and executes a script source string.
    pub fn eval_source(
        &mut self,
        src: &str,
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.eval_source_named(host, src, None)
    }

    /// Runs harness setup with hidden engine globals visible, then marks its chunks as engine code.
    pub fn with_harness_globals<T>(&mut self, f: impl FnOnce(&mut Vm) -> T) -> T {
        self.installing_builtins = true;
        let result = f(self);
        self.chunks.mark_builtins();
        self.installing_builtins = false;
        result
    }

    /// Parses, compiles, and executes a script with an optional source URL.
    pub fn eval_source_named(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        source: &str,
        url: Option<&str>,
    ) -> Result<Value, JsError> {
        let first = self.chunks.len();
        let chunk = if let Some(result) =
            crate::compiler::single_pass::try_compile_script_single_pass(
                source,
                &mut self.heap,
                &mut self.atoms,
                &mut self.chunks,
            ) {
            result?
        } else {
            let program = crate::parser::parse_script_with_proposals(
                source,
                &mut self.atoms,
                false,
                self.proposals,
            )?;
            crate::compiler::compile_script(
                &program,
                &mut self.heap,
                &mut self.atoms,
                &mut self.chunks,
                false,
            )?
        };
        if let Some(url) = url {
            self.chunks.set_source_url(first, url);
        }
        let this = self
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object);
        self.execute_chunk(chunk, this, &[], host)
    }

    /// Runs an entry chunk with `this` and `args` until it returns.
    pub fn execute_chunk(
        &mut self,
        chunk: ChunkId,
        this: Value,
        args: &[Value],
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.clear_pending_thrown();
        let base = self.enter_roots();
        self.root_temp(this);
        for &arg in args {
            self.root_temp(arg);
        }
        call::push_entry_frame(self, chunk, this, args)?;
        self.exit_roots(base);
        self.run_to_completion(host)
    }

    /// Calls any callable value from Rust, running JS callees to completion.
    pub fn call_value(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.call_value_weighted(callee, this, args, host, 1)
    }

    /// Calls a value from Rust with the stack weight of the entry it crosses.
    pub(crate) fn call_value_weighted(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        host: &mut dyn HostHooks<Vm>,
        weight: u32,
    ) -> Result<Value, JsError> {
        self.clear_pending_thrown();
        let base = self.enter_roots();
        self.root_temp(callee);
        self.root_temp(this);
        for &arg in args {
            self.root_temp(arg);
        }
        let outcome = call::call_value_inner(self, host, callee, this, args, weight);
        self.exit_roots(base);
        if outcome.is_ok() {
            self.clear_pending_thrown();
        }
        outcome
    }

    /// Runs the tier-up trampoline until the current entry completes.
    pub fn run_to_completion(&mut self, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        self.clear_pending_thrown();
        let mut guard = VmRunGuard::new(self);
        let run = std::panic::catch_unwind(AssertUnwindSafe(|| guard.run_loop(host)));
        match run {
            Ok(result) => {
                guard.armed = false;
                if result.is_ok() {
                    guard.vm.clear_pending_thrown();
                }
                result
            }
            Err(payload) => {
                drop(guard);
                std::panic::resume_unwind(payload);
            }
        }
    }

    /// Returns the top frame or `None` when no frame is active.
    #[inline]
    pub(crate) fn top_frame(&self) -> Option<&CallFrame> {
        self.frames.last()
    }

    /// Returns the source URL of the innermost active frame's chunk.
    pub(crate) fn active_source_url(&self) -> Option<&str> {
        let frame = self.frames.last()?;
        self.chunks
            .get(frame.chunk)
            .and_then(|chunk| chunk.source_url.as_deref())
    }

    /// Returns the register base of the top frame.
    #[inline]
    pub(crate) fn top_reg_base(&self) -> usize {
        self.top_frame().map_or(0, |frame| frame.reg_base as usize)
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

/// Unwind-safety guard restoring frame and root state on a Rust panic.
pub struct VmRunGuard<'a> {
    vm: &'a mut Vm,
    frames_len: usize,
    handle_len: usize,
    armed: bool,
}

impl<'a> VmRunGuard<'a> {
    fn new(vm: &'a mut Vm) -> Self {
        let frames_len = vm.frames.len();
        let handle_len = vm.handle_stack.len();
        Self {
            vm,
            frames_len,
            handle_len,
            armed: true,
        }
    }

    fn run_loop(&mut self, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        loop {
            match self.vm.run_u32(host) {
                RunStep::Return(value) => {
                    if let Some(error) = self.vm.pending_error.take() {
                        self.vm.clear_pending_thrown();
                        self.vm.pending_throw = None;
                        return Err(error);
                    }
                    if let Some(thrown) = self.vm.pending_throw.take() {
                        return Err(exception::thrown_to_error(self.vm, host, thrown));
                    }
                    return Ok(value);
                }
                RunStep::TierUpYield => continue,
            }
        }
    }
}

impl Drop for VmRunGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        while self.vm.frames.len() > self.frames_len {
            call::pop_frame_after_panic(self.vm);
        }
        if let Some(frame) = self.vm.frames.last().copied()
            && (frame.is_entry() || frame.is_invoke())
        {
            call::pop_frame_after_panic(self.vm);
        }
        if let Some(caller) = self.vm.frames.last().copied() {
            let top = call::caller_top(self.vm, caller);
            if self.vm.regs.len() < top {
                self.vm.regs.resize(top, Value::UNDEFINED);
            } else {
                self.vm.regs.truncate(top);
            }
        } else {
            self.vm.regs.clear();
        }
        self.vm.handle_stack.truncate(self.handle_len);
        self.vm.active_frames = self.vm.frames.len() as u32;
        self.vm.clear_pending();
    }
}

pub(crate) fn make_closure_value(vm: &mut Vm, chunk: ChunkId) -> ObjectId {
    let data = ClosureData {
        chunk: Some(chunk),
        env: None,
        upvalues: Vec::new(),
        home: None,
    };
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= crate::heap::FLAG_CALLABLE;
    vm.alloc_object_with_closure(&header, data)
}

impl Vm {
    /// Allocates a closure object and its arena payload while keeping it rooted.
    pub(crate) fn alloc_object_with_closure(
        &mut self,
        header: &ObjHeader,
        data: ClosureData,
    ) -> ObjectId {
        let base = self.enter_roots();
        let id = self.heap.alloc_object(SlabClass::Class0, *header);
        self.heap.roots.push(Value::from_object(id));
        let index = self.heap.alloc_closure(data);
        let mut patched = self.heap.header(id);
        patched.payload = u64::from(index);
        self.heap.set_header(id, &patched);
        self.exit_roots(base);
        id
    }
}

/// RAII guard counting one nested native or Rust-entry call on a VM.
pub(crate) struct NativeCallGuard<'a> {
    pub(crate) vm: &'a mut Vm,
    weight: u32,
}

impl<'a> NativeCallGuard<'a> {
    pub(crate) fn enter(vm: &'a mut Vm) -> Option<Self> {
        Self::enter_weighted(vm, 1)
    }

    pub(crate) fn enter_weighted(vm: &'a mut Vm, weight: u32) -> Option<Self> {
        if vm.native_depth >= MAX_NATIVE_DEPTH {
            return None;
        }
        let probe = 0u8;
        let addr = core::hint::black_box(&probe as *const u8 as usize);
        if vm.native_depth == 0 {
            vm.stack_base = addr;
        } else {
            let estimate = vm.stack_base.abs_diff(addr)
                + 512usize * (vm.stack_weight.saturating_add(weight) as usize);
            if estimate > STACK_BUDGET {
                return None;
            }
        }
        vm.native_depth = vm.native_depth.saturating_add(1);
        vm.stack_weight = vm.stack_weight.saturating_add(weight);
        Some(Self { vm, weight })
    }
}

impl Drop for NativeCallGuard<'_> {
    fn drop(&mut self) {
        self.vm.native_depth = self.vm.native_depth.saturating_sub(1);
        self.vm.stack_weight = self.vm.stack_weight.saturating_sub(self.weight);
        if self.vm.native_depth == 0 {
            self.vm.stack_base = 0;
            self.vm.stack_weight = 0;
        }
    }
}

#[cfg(test)]
mod safety_tests {
    use crate::error::ErrorKind;

    #[test]
    fn fused_compare_reloads_after_value_of_allocates() {
        let source = r#"
            var count = 0, o;
            var x = { valueOf: function () {
                for (var i = 0; i < 5000; i++) { o = { v: i }; }
                count++;
                return 10;
            } };
            var loops = 0;
            while (x < 5) { loops++; }
            [loops, count, o.v].join();
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("fused compare"),
            "0,1,4999"
        );
    }

    #[test]
    fn native_call_reentry_hits_the_depth_limit() {
        let mut engine = crate::Engine::new().expect("engine");
        let source = r#"
            var apply = Function.prototype.apply;
            var list = [apply];
            list.push(list);
            apply.apply(apply, list);
        "#;
        let error = engine
            .eval_script(source)
            .expect_err("unbounded native recursion");
        assert_eq!(error.kind, ErrorKind::RangeError, "{}", error.message);
        assert_eq!(
            error.message,
            "RuntimeLimitError: Maximum call stack size exceeded"
        );
        assert_eq!(engine.eval_script("1 + 1").expect("recovers"), "2");
    }

    #[test]
    fn huge_array_length_does_not_materialize_dense_elements() {
        let source = r#"
            var a = [];
            a.length = 4294967295;
            [a.length, 0 in a, a[0] === undefined].join();
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("huge array length"),
            "4294967295,false,true"
        );
    }

    #[test]
    fn sloppy_eval_bindings_survive_collection() {
        let value = crate::eval_fresh("eval('var x = 77'); x").expect("sloppy eval");
        assert_eq!(value, "77");
    }

    #[test]
    fn string_doubling_rejects_rope_overflow() {
        let source = r#"
            var s = "aa";
            for (let i = 0; i < 32; i++) s = s + s;
        "#;
        let error = crate::eval_fresh(source).expect_err("rope overflow");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }
}
