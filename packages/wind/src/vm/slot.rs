// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-address static slot for the active `Vm` during `run_u32`.

use core::cell::{Cell, RefCell};
use alloc::vec::Vec;

use crate::collections::{FxHashMap, FxHashSet};

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::ChunkArena;
use crate::heap::Heap;
use crate::host::HostHooks;
use crate::realm::Intrinsics;

use super::{RunStep, Vm};

const _: () = assert!(core::mem::size_of::<Option<Vm>>() == core::mem::size_of::<Vm>());

crate::platform::wind_local! {
    static SLOT: RefCell<Option<Vm>> = const { RefCell::new(None) };
    static ACTIVE_BODY: Cell<usize> = const { Cell::new(0) };
    static ACTIVE_CODE: Cell<usize> = const { Cell::new(0) };
    static ACTIVE_UPVALS: Cell<usize> = const { Cell::new(0) };
    static ACTIVE_UPVALS_LEN: Cell<u32> = const { Cell::new(0) };
}

struct ActiveFrameGuard {
    saved: (usize, usize, usize, u32),
    #[cfg(any(test, debug_assertions))]
    checked: super::raw_check::SavedState,
}

impl ActiveFrameGuard {
    #[inline(always)]
    fn enter() -> Self {
        Self {
            saved: (
                ACTIVE_BODY.with(Cell::get),
                ACTIVE_CODE.with(Cell::get),
                ACTIVE_UPVALS.with(Cell::get),
                ACTIVE_UPVALS_LEN.with(Cell::get),
            ),
            #[cfg(any(test, debug_assertions))]
            checked: super::raw_check::capture(),
        }
    }
}

impl Drop for ActiveFrameGuard {
    #[inline(always)]
    fn drop(&mut self) {
        set_active_frame(self.saved.0, self.saved.1, self.saved.2, self.saved.3);
        #[cfg(any(test, debug_assertions))]
        super::raw_check::restore(self.checked);
    }
}

/// Saves and restores the active-frame cells once across a batch of nested runs.
/// Microtask drains have no active caller frame between sibling jobs.
#[inline(always)]
pub(crate) fn with_active_frame_guard<R>(body: impl FnOnce() -> R) -> R {
    let _active = ActiveFrameGuard::enter();
    body()
}

/// Records the running frame's chunk, code start, and upvalue slice in static cells.
/// Keeping them out of `Pin` removes loop phis so TurboFan keeps `pc` in a register.
#[inline(always)]
pub(super) fn set_active_frame(body: usize, code: usize, upvals: usize, upvals_len: u32) {
    ACTIVE_BODY.with(|cell| cell.set(body));
    ACTIVE_CODE.with(|cell| cell.set(code));
    ACTIVE_UPVALS.with(|cell| cell.set(upvals));
    ACTIVE_UPVALS_LEN.with(|cell| cell.set(upvals_len));
}

/// Updates `ACTIVE_BODY` ahead of reading `code.as_ptr()` in `Resume::at_regs`.
/// Paired with `set_active_rest` so each static cell is written once per return.
#[inline(always)]
pub(super) fn set_active_body(body: usize) {
    ACTIVE_BODY.with(|cell| cell.set(body));
}

/// Finishes updating the active frame cells after `set_active_body` exposes `code`.
/// Avoids writing `ACTIVE_CODE` twice during `Resume::at_regs`.
#[inline(always)]
pub(super) fn set_active_rest(code: usize, upvals: usize, upvals_len: u32) {
    ACTIVE_CODE.with(|cell| cell.set(code));
    ACTIVE_UPVALS.with(|cell| cell.set(upvals));
    ACTIVE_UPVALS_LEN.with(|cell| cell.set(upvals_len));
}

#[inline(always)]
pub(super) fn active_code() -> usize {
    ACTIVE_CODE.with(Cell::get)
}

#[inline(always)]
pub(super) fn active_body() -> usize {
    ACTIVE_BODY.with(Cell::get)
}

#[inline(always)]
pub(super) fn active_upvals() -> usize {
    ACTIVE_UPVALS.with(Cell::get)
}

#[inline(always)]
pub(super) fn active_upvals_len() -> u32 {
    ACTIVE_UPVALS_LEN.with(Cell::get)
}

/// Captures the four active-frame thread-local cells for unwind restoration assertions.
/// Compiled only in tests so production builds emit no extra accessor code.
#[cfg(test)]
pub(crate) fn active_snapshot() -> (usize, usize, usize, u32) {
    (
        active_body(),
        active_code(),
        active_upvals(),
        active_upvals_len(),
    )
}

/// Returns the constant address of the thread-local VM slot for pointer-equality checks.
/// Shared by `run_bytecode` and any future helper specialized on the active slot.
#[inline(always)]
pub(crate) fn addr() -> *mut Vm {
    SLOT.with(|cell| cell.as_ptr().cast::<Vm>())
}

/// Reports `true` on native release builds where `SLOT` cannot constant-fold.
/// Kept as a function so `else` slow-path branches stay reachable to dead-code lints.
#[cfg(not(any(target_arch = "wasm32", test)))]
#[inline(always)]
pub(crate) fn native_slot_active(_vm: *const Vm) -> bool {
    true
}

/// Checks whether `$vm` is the Wasm fixed-address slot, expanding to raw `ptr::eq`.
/// Preserves byte-identical Wasm codegen and keeps dual-path `slot` tests exercised.
#[cfg(any(target_arch = "wasm32", test))]
macro_rules! is_active_slot {
    ($vm:expr) => {
        core::ptr::eq($vm, $crate::vm::slot::addr())
    };
}

/// Reports the slot check as always true on native release builds where `SLOT` is TLS.
/// Drops per-site TLS destructor registrations and duplicate slow branches from `run_u32`.
#[cfg(not(any(target_arch = "wasm32", test)))]
macro_rules! is_active_slot {
    ($vm:expr) => {
        $crate::vm::slot::native_slot_active($vm)
    };
}

pub(crate) use is_active_slot;

/// Generates a `ptr::eq` dispatcher to a constant-address `*_slot` copy and a cold `*_slow` copy.
/// Callers already on `SLOT` fold the check to `true` and omit the `vm` parameter entirely.
macro_rules! slot_dispatch {
    (
        $vis:vis fn $name:ident -> ($slot_fn:ident, $slow_fn:ident, $body_fn:ident)(
            $vm:ident : &mut $vm_ty:ty $(, $arg:ident : $ty:ty)* $(,)?
        ) -> $ret:ty
    ) => {
        #[inline(always)]
        $vis fn $name($vm: &mut $vm_ty $(, $arg: $ty)*) -> $ret {
            if $crate::vm::slot::is_active_slot!($vm) {
                $slot_fn($vm $(, $arg)*)
            } else {
                $slow_fn($vm $(, $arg)*)
            }
        }

        #[inline(never)]
        fn $slot_fn($vm: &mut $vm_ty $(, $arg: $ty)*) -> $ret {
            $body_fn($vm $(, $arg)*)
        }

        #[cold]
        #[inline(never)]
        #[optimize(size)]
        fn $slow_fn($vm: &mut $vm_ty $(, $arg: $ty)*) -> $ret {
            $body_fn($vm $(, $arg)*)
        }
    };
}

pub(crate) use slot_dispatch;

struct SwapGuard<'a> {
    caller: &'a mut Vm,
    slot: &'a mut Vm,
    armed: bool,
}

impl<'a> SwapGuard<'a> {
    #[inline(always)]
    fn enter(caller: &'a mut Vm, slot: &'a mut Vm) -> Self {
        core::mem::swap(caller, slot);
        Self {
            caller,
            slot,
            armed: true,
        }
    }

    #[inline(always)]
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SwapGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if self.armed {
            self.slot.poison();
        }
        core::mem::swap(self.caller, self.slot);
    }
}

/// Builds the zero-allocation placeholder VM that the static slot starts with.
/// Every table stays empty so swapping the active VM in pins no memory behind `Heap::cells`.
#[cold]
#[inline(never)]
#[optimize(size)]
fn empty_placeholder() -> Vm {
    Vm {
        call_cache: super::call::CallCache::empty_placeholder(),
        heap: Heap::empty_placeholder(),
        atoms: AtomTable::with_seed(0),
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
        scratch: super::ScratchPool::default(),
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
        parked_gen: super::iter::ParkedSlot::empty(),
        frames: Vec::new(),
        cold_frames: Vec::new(),
        cold_frames_free: Vec::new(),
        handle_stack: Vec::new(),
        kept_targets: FxHashSet::default(),
        job_epoch: 0,
        global_object: None,
        symbol_registry: None,
        globals: Vec::new(),
        global_index: super::GlobalIndex::default(),
        hidden_globals: FxHashMap::default(),
        module_slot_bits: Vec::new(),
        module_atoms: Vec::new(),
        source_tables: Default::default(),
        installing_builtins: false,
        live_globals: FxHashMap::default(),
        global_cache: super::global_cache::GlobalCache::default(),
        open_upvals: Vec::new(),
        open_upvals_top: 0,
        open_for_slot: Vec::new(),
        natives: Vec::new(),
        native_objects: Vec::new(),
        host_roots: super::HostRoots::default(),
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
        tier_up: super::TierUpState::default(),
        native_depth: 0,
        stack_base: 0,
        stack_weight: 0,
        tier_up_yields: 0,
        proto_cache: super::ic::ProtoCache::empty(),
        name_lists: super::name_lists::NameLists::empty_placeholder(),
        constructor_shapes: super::instance_of::ConstructorShapes::default(),
        type_names: [None; super::ops::TYPE_NAMES.len()],
        to_string_tags: [None; 12],
        private_names: super::private_ops::PrivateNames::default(),
        proposals: false,
        can_block: true,
        has_dynamic_binding: false,
        suspended_exec_depth: 0,
    }
}

/// Runs `body` with `vm` swapped into the static slot once when free.
/// Avoids swapping the whole `Vm` per reaction inside microtask or callback loops.
#[inline(always)]
pub(crate) fn with_slot<R>(vm: &mut Vm, body: impl FnOnce(&mut Vm) -> R) -> R {
    if core::ptr::eq(vm, addr()) {
        return body(vm);
    }
    with_slot_outer(vm, body)
}

/// Non-generic outer swap path so `with_slot` callers share one `SwapGuard` frame.
#[inline(never)]
fn with_slot_outer_dyn(vm: &mut Vm, body: &mut dyn FnMut(&mut Vm)) {
    SLOT.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let slot_vm = guard.get_or_insert_with(empty_placeholder);
            let mut lease = SwapGuard::enter(vm, slot_vm);
            body(lease.slot);
            lease.disarm();
            return;
        }
        body(vm);
    });
}

/// Outlined outer swap path for `with_slot` so nested `ptr::eq` hits add no guard frame.
/// Falls back to running directly on `vm` if another realm currently holds the slot.
#[inline(always)]
fn with_slot_outer<R>(vm: &mut Vm, body: impl FnOnce(&mut Vm) -> R) -> R {
    let mut body = Some(body);
    let mut out = None;
    with_slot_outer_dyn(vm, &mut |vm| {
        if let Some(f) = body.take() {
            out = Some(f(vm));
        }
    });
    match out {
        Some(value) => value,
        None => unreachable!(),
    }
}

/// Swaps `vm` into the static slot for the outermost run, or falls back when busy.
/// Outlined so nested calls hitting `ptr::eq` add no guard frame to the 512-deep stack.
#[inline(never)]
fn run_outer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> RunStep {
    SLOT.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let slot_vm = guard.get_or_insert_with(empty_placeholder);
            let mut lease = SwapGuard::enter(vm, slot_vm);
            let step = lease.slot.run_u32(host);
            lease.disarm();
            return step;
        }
        vm.run_u32_slow(host)
    })
}

impl Vm {
    /// Enters `run_u32` at a constant Wasm address when the static slot is free or active.
    /// Nested entries on the same VM skip borrowing and swapping via `ptr::eq`.
    #[inline(always)]
    pub(crate) fn run_bytecode(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        let _active = ActiveFrameGuard::enter();
        let slot_addr = addr();
        if core::ptr::eq(self, slot_addr) {
            return self.run_u32(host);
        }
        run_outer(self, host)
    }

    /// Enters `run_u32` without saving `ACTIVE_*` cells; caller holds `with_active_frame_guard`.
    /// Keeps the `ptr::eq` guard so `run_u32` only ever receives the constant `SLOT` address.
    #[inline(always)]
    pub(crate) fn run_bytecode_unguarded(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        if core::ptr::eq(self, addr()) {
            return self.run_u32(host);
        }
        run_outer(self, host)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SLOT, Vm, active_body, active_code, active_upvals, active_upvals_len, empty_placeholder,
    };
    use std::sync::{Arc, Mutex};
    use alloc::string::String;
    use alloc::vec::Vec;

    use crate::error::JsError;
    use crate::host::{CodeStore, HostHandle, HostHooks};
    use crate::value::{ChunkId, Value};
    use crate::{DefaultHost, Engine, Realm};

    #[test]
    fn option_vm_payload_at_offset_zero() {
        let opt: Option<Vm> = Some(empty_placeholder());
        let payload = opt.as_ref().expect("some") as *const Vm;
        assert!(core::ptr::eq(
            payload,
            (&opt as *const Option<Vm>).cast::<Vm>()
        ));
    }

    #[test]
    fn empty_placeholder_has_zero_capacity_tables() {
        let vm = empty_placeholder();
        assert_eq!(vm.heap.id(), 0);
        assert_eq!(vm.heap.cells.capacity(), 0);
        assert_eq!(vm.heap.page_class.capacity(), 0);
        assert_eq!(vm.heap.shapes.len(), 0);
        assert_eq!(vm.atoms.len(), 0);
        assert_eq!(vm.regs.capacity(), 0);
        assert_eq!(vm.frames.capacity(), 0);
        assert_eq!(vm.lazy_store.scripts.capacity(), 0);
        assert_eq!(vm.lazy_store.entries.capacity(), 0);
        assert_eq!(vm.heap.strings.shared.capacity(), 0);
    }

    #[test]
    fn nested_run_and_microtasks_restore_active_frame() {
        let result = crate::eval_fresh(
            "(() => {
              const outerConst = 'ok';
              let captured = 10;
              const obj = {
                get v() { return captured + 5; },
                set v(next) { captured = next; },
              };
              const sorted = [3, 1, 2].sort((a, b) => a - b);
              const g = obj.v;
              obj.v = 11;
              const proxy = new Proxy({ p: 22 }, { get(target, key) { return target[key]; } });
              const p = proxy.p;
              return outerConst + ':' + sorted.join(',') + ':' + g + ':' + captured + ':' + p;
            })()",
        )
        .expect("nested");
        assert_eq!(result, "ok:1,2,3:15:11:22");

        let mut engine = Engine::new().expect("engine");
        let value = engine
            .eval_value(
                "var done = 0;
                 let p = Promise.resolve();
                 for (let i = 0; i < 50; i++) p = p.then(() => { done++; });
                 p;",
            )
            .expect("chain");
        crate::finish_job(
            &mut engine.realm_mut().vm,
            &mut DefaultHost,
            value,
            usize::MAX,
        )
        .expect("drain");
        assert_eq!(engine.eval_script("done").expect("done"), "50");
    }

    struct CrossRealmHost {
        other: Realm,
        inner_sum: Option<i32>,
        slot_was_busy: bool,
        body_preserved: bool,
        upvals_preserved: bool,
    }

    impl HostHooks<Vm> for CrossRealmHost {
        fn random_f64(&mut self) -> f64 {
            self.slot_was_busy = SLOT.with(|cell| cell.try_borrow_mut().is_err());
            let saved_body = active_body();
            let saved_code = active_code();
            let saved_upvals = active_upvals();
            let saved_upvals_len = active_upvals_len();
            let value = self
                .other
                .eval_value(
                    "let s = 0; for (let i = 1; i <= 10; i++) s += i; s",
                    &mut DefaultHost,
                )
                .expect("inner");
            self.inner_sum = value.as_i32();
            self.body_preserved = active_body() == saved_body && active_code() == saved_code;
            self.upvals_preserved =
                active_upvals() == saved_upvals && active_upvals_len() == saved_upvals_len;
            0.5
        }
    }

    #[test]
    fn cross_realm_reentry_uses_slow_loop_and_restores_cells() {
        let mut realm_a = Realm::new().expect("a");
        let realm_b = Realm::new().expect("b");
        let mut host = CrossRealmHost {
            other: realm_b,
            inner_sum: None,
            slot_was_busy: false,
            body_preserved: false,
            upvals_preserved: false,
        };
        let value = realm_a
            .eval_value(
                "(() => {
                   let x = 7;
                   const tag = 'outer';
                   const r = Math.random();
                   const box = { get n() { return x + 3; } };
                   return tag + ':' + (r * 2) + ':' + box.n;
                 })()",
                &mut host,
            )
            .expect("outer");
        let id = value.as_string().expect("string");
        assert_eq!(
            realm_a.vm.heap.strings.to_rust_string_lossy(id),
            "outer:1:10"
        );
        assert!(host.slot_was_busy);
        assert!(host.body_preserved);
        assert!(host.upvals_preserved);
        assert_eq!(host.inner_sum, Some(55));
        let result = host
            .other
            .eval_value("40 + 2", &mut DefaultHost)
            .expect("b");
        assert_eq!(result.as_i32(), Some(42));
    }

    struct PanicHost;

    impl HostHooks<Vm> for PanicHost {
        fn random_f64(&mut self) -> f64 {
            panic!("host boom");
        }
    }

    #[test]
    fn panic_unwind_restores_vm_and_releases_slot() {
        let mut realm = Realm::new().expect("realm");
        realm
            .eval_value("var keep = 41;", &mut DefaultHost)
            .expect("setup");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            realm.eval_value("Math.random()", &mut PanicHost)
        }));
        assert!(outcome.is_err());
        assert!(
            active_body() == 0
                && active_code() == 0
                && active_upvals() == 0
                && active_upvals_len() == 0
        );
        assert!(SLOT.with(|cell| cell.try_borrow_mut().is_ok()));
        assert!(realm.vm.is_poisoned());
        let err = realm
            .eval_value("keep + 1", &mut DefaultHost)
            .expect_err("poisoned VM must refuse subsequent execution");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
    }

    struct MemStore(Mutex<Vec<Vec<u8>>>);

    impl CodeStore for MemStore {
        fn min_bytes(&self) -> usize {
            1
        }

        fn put(&self, bytes: &[u8]) -> Option<u32> {
            let mut entries = self.0.lock().expect("entries");
            entries.push(bytes.to_vec());
            Some(entries.len() as u32 - 1)
        }

        fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
            let entries = self.0.lock().expect("entries");
            let Some(bytes) = entries.get(key as usize) else {
                return false;
            };
            let Some(slice) = bytes.get(offset..offset.saturating_add(len)) else {
                return false;
            };
            out.clear();
            out.extend_from_slice(slice);
            true
        }

        fn release(&self, key: u32, _len: usize) {
            let mut entries = self.0.lock().expect("entries");
            if let Some(entry) = entries.get_mut(key as usize) {
                entry.clear();
            }
        }
    }

    struct EvictHost {
        active: bool,
        store: Arc<MemStore>,
        read_chunk: ChunkId,
        helper_chunk: ChunkId,
        evictions: usize,
    }

    impl HostHooks<Vm> for EvictHost {
        fn host_call(
            &mut self,
            vm: &mut Vm,
            _handle: HostHandle,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            if self.active {
                assert!(
                    !vm.evict_chunk(self.read_chunk, self.store.as_ref())
                        .expect("active")
                );
                assert!(
                    vm.evict_chunk(self.helper_chunk, self.store.as_ref())
                        .expect("helper")
                );
                assert!(
                    vm.chunks
                        .get(self.helper_chunk)
                        .and_then(|c| c.as_resident())
                        .is_none()
                );
                self.evictions += 1;
            }
            Ok(Value::UNDEFINED)
        }
    }

    #[test]
    fn getter_evicts_and_reloads_chunk_while_active_chunk_stays_pinned() {
        let mut realm = Realm::new().expect("realm");
        let store = Arc::new(MemStore(Mutex::new(Vec::new())));
        let shared: Arc<dyn CodeStore + Send + Sync> = store.clone();
        realm.vm.set_code_store(shared);
        let first_index = realm.vm.chunks.len();
        let callable = realm.vm.alloc_host_object(HostHandle::new(1), true);
        realm.vm.root_temp(callable);
        let atom = realm.vm.intern("hostEvict");
        realm.vm.declare_global(atom, callable, true);
        let read_atom = realm.vm.intern("read");
        let helper_atom = realm.vm.intern("helper");
        let mut host = EvictHost {
            active: false,
            store: store.clone(),
            read_chunk: ChunkId::new(core::num::NonZeroU32::MIN),
            helper_chunk: ChunkId::new(core::num::NonZeroU32::MIN),
            evictions: 0,
        };
        let warm = realm
            .eval_value(
                "function helper(x) { return x * 3 + 1; }
                 var a = { k: 1, get v() { hostEvict(); return helper(this.k); } };
                 var b = { m: 2, k: 4, get v() { hostEvict(); return helper(this.k) + this.m; } };
                 function read(o) { return o.v; }
                 read(a) + read(b)",
                &mut host,
            )
            .expect("warm");
        assert_eq!(warm.as_i32(), Some(19));
        let (mut read_chunk, mut helper_chunk) = (None, None);
        for raw in (first_index + 1)..=realm.vm.chunks.len() {
            let id = ChunkId::new(core::num::NonZeroU32::new(raw as u32).expect("nonzero"));
            let Some(body) = realm.vm.chunks.get(id).and_then(|c| c.as_resident()) else {
                continue;
            };
            if body.name == read_atom {
                read_chunk = Some(id);
            } else if body.name == helper_atom {
                helper_chunk = Some(id);
            }
        }
        let read_chunk = read_chunk.expect("read chunk");
        let helper_chunk = helper_chunk.expect("helper chunk");
        host.read_chunk = read_chunk;
        host.helper_chunk = helper_chunk;
        host.active = true;
        let value = realm
            .eval_value("read(a) + read(b)", &mut host)
            .expect("evicting");
        assert_eq!(value.as_i32(), Some(19));
        assert_eq!(host.evictions, 2);
        assert!(
            realm
                .vm
                .chunks
                .get(helper_chunk)
                .and_then(|c| c.as_resident())
                .is_some()
        );
    }

    struct CloneHost {
        saw_frames: bool,
        saw_parked: bool,
        clone_panicked: bool,
    }

    impl HostHooks<Vm> for CloneHost {
        fn host_call(
            &mut self,
            vm: &mut Vm,
            _handle: HostHandle,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            self.saw_frames = !vm.frames.is_empty();
            self.saw_parked = vm.parked_gen.is_some();
            self.clone_panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = vm.clone();
            }))
            .is_err();
            Ok(Value::UNDEFINED)
        }
    }

    #[test]
    fn clone_refuses_active_run_and_parked_generator() {
        let mut realm = Realm::new().expect("realm");
        let callable = realm.vm.alloc_host_object(HostHandle::new(1), true);
        realm.vm.root_temp(callable);
        let atom = realm.vm.intern("hostClone");
        realm.vm.declare_global(atom, callable, true);
        let mut host = CloneHost {
            saw_frames: false,
            saw_parked: false,
            clone_panicked: false,
        };
        let value = realm
            .eval_value(
                "(() => {
                   function* seq() { yield 1; yield 2; yield 3; }
                   let sum = 0;
                   for (const x of seq()) {
                     if (x === 1) hostClone();
                     sum += x;
                   }
                   return sum;
                 })()",
                &mut host,
            )
            .expect("generator");
        assert_eq!(value.as_i32(), Some(6));
        assert!(host.saw_frames);
        assert!(host.saw_parked);
        assert!(host.clone_panicked);
        assert!(realm.vm.frames.is_empty() && realm.vm.parked_gen.is_none());
        let cloned = realm.vm.clone();
        assert!(cloned.frames.is_empty() && cloned.parked_gen.is_none());
    }

    struct BusySlotHost<'a> {
        other: Realm,
        script: &'a str,
        result: Option<String>,
    }

    impl HostHooks<Vm> for BusySlotHost<'_> {
        fn random_f64(&mut self) -> f64 {
            let value = self
                .other
                .eval_value(self.script, &mut DefaultHost)
                .expect("inner");
            let id = value.as_string().expect("string");
            self.result = Some(self.other.vm.heap.strings.to_rust_string_lossy(id));
            0.5
        }
    }

    fn eval_with_busy_slot(script: &str) -> String {
        let mut outer = Realm::new().expect("outer");
        let mut host = BusySlotHost {
            other: Realm::new().expect("inner"),
            script,
            result: None,
        };
        outer.eval_value("Math.random()", &mut host).expect("outer");
        host.result.expect("inner result")
    }

    fn assert_both_slot_paths(script: &str, expected: &str) {
        assert_eq!(crate::eval_fresh(script).expect("normal"), expected);
        assert_eq!(eval_with_busy_slot(script), expected);
    }

    #[test]
    fn plain_bound_and_apply_entries_preserve_upvalues() {
        let script = r#"(() => {
          let outer = 10;
          const make = (base) => (x = 2) => base + x;
          return (() => {
            const plain = make(100);
            const bound0 = make(200).bind(null);
            const bound1 = make(300).bind(null, 5);
            const out = [];
            out.push(plain(1));
            out.push(outer);
            out.push(bound0());
            out.push(outer);
            out.push(bound1());
            out.push(outer);
            out.push(plain.apply(null, [3]));
            outer += 4;
            out.push(outer);
            return out.join(',');
          })();
        })()"#;
        assert_both_slot_paths(script, "101,10,202,10,305,10,103,14");
    }

    #[test]
    fn parked_generator_yield_and_resume_preserve_upvalues() {
        let script = r#"(() => {
          let outerCap = 100;
          const makeGen = (start) => {
            let genCap = start;
            return function* () {
              for (let i = 1; i <= 4; i++) {
                yield genCap + outerCap + i;
                genCap += 10;
              }
            };
          };
          return (() => {
            const out = [];
            for (const v of makeGen(1)()) {
              out.push(v);
              outerCap += 1;
            }
            return out.join(',') + ':' + outerCap;
          })();
        })()"#;
        assert_both_slot_paths(script, "102,114,126,138:104");
    }

    #[test]
    fn sort_in_loop_preserves_comparator_and_outer_upvalues() {
        let script = r#"(() => {
          let outerCap = 7;
          const makeCmp = (dir) => (a, b) => (a - b) * dir;
          return (() => {
            const sorted = [4, 1, 3, 2, 5].sort(makeCmp(-1));
            outerCap += 3;
            return sorted.join(',') + ':' + outerCap;
          })();
        })()"#;
        assert_both_slot_paths(script, "5,4,3,2,1:10");
    }

    #[test]
    fn round_in_loop_methods_preserve_upvalues() {
        let script = r#"(() => {
          let outerCap = 50;
          const bias = 10;
          const min = 4;
          const mul = 2;
          return (() => {
            let total = 0;
            [1, 2, 3].forEach((x) => { total += outerCap + x; });
            const mapped = [1, 2, 3].map((x) => x + bias);
            const mid = outerCap;
            const filtered = [3, 4, 5].filter((x) => x >= min);
            const found = [3, 4, 5].find((x) => x >= min);
            const reduced = [1, 2, 3].reduce((a, b) => a + b * mul, 0);
            outerCap += 5;
            return [
              total,
              mapped.join('.'),
              mid,
              filtered.join('.'),
              found,
              reduced,
              outerCap,
            ].join('|');
          })();
        })()"#;
        assert_both_slot_paths(script, "156|11.12.13|50|4.5|4|12|55");
    }

    #[test]
    fn construct_super_and_field_init_preserve_upvalues() {
        let script = r#"(() => {
          let outerCap = 1000;
          const fieldCap = 25;
          class Base {
            base = fieldCap;
            constructor(x) { this.x = x; }
          }
          class Sub extends Base {
            sub = fieldCap + this.x;
            constructor(x) { super(x); }
          }
          return (() => {
            const out = [];
            for (let i = 0; i < 3; i++) {
              const b = new Base(i);
              const s = new Sub(i);
              out.push(outerCap + b.base + s.sub + b.x);
              outerCap += 1;
            }
            return out.join(',') + ':' + outerCap;
          })();
        })()"#;
        assert_both_slot_paths(script, "1050,1053,1056:1003");
    }

    #[test]
    fn in_loop_accessors_and_proxy_get_preserve_upvalues() {
        let script = r#"(() => {
          let outerCap = 10;
          let g = 9;
          let s = 0;
          let p = 14;
          const obj = {
            get v() { g += 1; return g; },
            set v(next) { s = next; },
          };
          const proxy = new Proxy({ a: 1 }, {
            get(target, key) { p += 1; return p; },
          });
          return (() => {
            const out = [];
            for (let i = 0; i < 3; i++) {
              const gv = obj.v;
              const pv = proxy.a;
              obj.v = gv + 2;
              out.push(gv + s + pv);
              outerCap += 1;
            }
            return out.join(',') + ':' + outerCap;
          })();
        })()"#;
        assert_both_slot_paths(script, "37,40,43:13");
    }

    #[test]
    fn step_fast_slot_and_slow_match() {
        let script = r#"(() => {
          const xs = [1, 2, 3, 4, 5, 6];
          let fe = 0;
          xs.forEach((x, i) => { fe += x * (i + 1); });
          const mapped = xs.map((x) => x * 2 + 1);
          const filtered = xs.filter((x) => (x & 1) === 0);
          const found = xs.find((x) => x > 4);
          const reduced = xs.reduce((acc, x) => acc + x * x, 0);
          return [fe, mapped.join('.'), filtered.join('.'), found, reduced].join('|');
        })()"#;
        assert_both_slot_paths(script, "91|3.5.7.9.11.13|2.4.6|5|91");
    }

    #[test]
    fn step_sort_fast_slot_and_slow_match() {
        let script = r#"(() => {
          const a = [9, 2, 7, 1, 8, 3, 6, 4, 5, 0];
          a.sort((x, y, extra) => (extra === undefined ? x - y : 0));
          const b = [1.5, -0.5, 2.25, 0.0, -2.5];
          b.sort((x, y) => y - x);
          return a.join(',') + '|' + b.join(',');
        })()"#;
        assert_both_slot_paths(script, "0,1,2,3,4,5,6,7,8,9|2.25,1.5,0,-0.5,-2.5");
    }

    #[test]
    fn set_global_property_at_slot_and_slow_match() {
        let script = r#"var g = 0;
        function bump(n) {
          for (let i = 1; i <= n; i++) g = g + i;
          return g + ':' + globalThis.g;
        }
        bump(20);"#;
        assert_both_slot_paths(script, "210:210");
    }

    #[test]
    fn call_known_slot_and_slow_match() {
        let script = r#"(() => {
          const m = new Map([[1, 10]]);
          m.set(2, 20);
          const k = {};
          const wm = new WeakMap([[k, 30]]);
          const ws = new WeakSet([k]);
          const arr = [];
          arr.push(1);
          arr.push(2, 3);
          const popped = arr.pop();
          const joined = arr.join("-");
          const rope = "abcdef".repeat(4) + "xyz";
          const cc = rope.charCodeAt(24);
          const s42 = String(42);
          function add(a, b, c, d) {
            return (this ? this.base : 0) + (a || 0) + (b || 0) + (c || 0) + (d || 0);
          }
          const box = { base: 100 };
          const c0 = add.call(box);
          const c2 = add.call(box, 1, 2);
          const c4 = add.call(box, 1, 2, 3, 4);
          const ap = add.apply(box, [5, 6]);
          const nc = Array.prototype.join.call([7, 8], "/");
          function* gen() { yield 11; yield 22; }
          const g = gen();
          const gn = g.next().value + g.next().value;
          const ao5 = Array.of(1, 2, 3, 4, 5).length;
          const ko = Object.keys({ a: 1, b: 2 }).length;
          const ke = Object.keys({}).length;
          const sp = "a,b,c".split(",").length;
          const hc = Object.prototype.hasOwnProperty.call({ a: 1 }, "a");
          const dn = Date.now() >= 0;
          let err = "";
          try { WeakMap.prototype.get.call({}, k); } catch (e) { err = e.name; }
          return [
            m.get(1), m.get(2), wm.get(k), wm.has(k), ws.has(k),
            popped, joined, cc, s42, c0, c2, c4, ap, nc, gn, ao5, err,
            ko, ke, sp, hc, dn
          ].join("|");
        })()"#;
        assert_both_slot_paths(
            script,
            "10|20|30|true|true|3|1-2|120|42|100|103|110|111|7/8|33|5|TypeError|2|0|3|true|true",
        );
    }

    #[test]
    fn parallel_threads_use_independent_slots() {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    let result =
                        crate::eval_fresh("let s = 0; for (let i = 1; i <= 100; i++) s += i; s")
                            .expect("eval");
                    assert_eq!(result, "5050");
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("thread");
        }
    }
}
