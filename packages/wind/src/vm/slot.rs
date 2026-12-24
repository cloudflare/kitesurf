// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-address static slot for the active `Vm` during `run_u32`.

use core::cell::{Cell, RefCell};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::ChunkArena;
use crate::heap::Heap;
use crate::host::HostHooks;
use crate::realm::Intrinsics;

use super::{RunStep, Vm};

const _: () = assert!(core::mem::size_of::<Option<Vm>>() == core::mem::size_of::<Vm>());

thread_local! {
    static SLOT: RefCell<Option<Vm>> = const { RefCell::new(None) };
    static ACTIVE_BODY: Cell<usize> = const { Cell::new(0) };
    static ACTIVE_UPVALS: Cell<usize> = const { Cell::new(0) };
    static ACTIVE_UPVALS_LEN: Cell<u32> = const { Cell::new(0) };
}

struct ActiveFrameGuard {
    saved: (usize, usize, u32),
}

impl ActiveFrameGuard {
    #[inline(always)]
    fn enter() -> Self {
        Self {
            saved: (
                ACTIVE_BODY.with(Cell::get),
                ACTIVE_UPVALS.with(Cell::get),
                ACTIVE_UPVALS_LEN.with(Cell::get),
            ),
        }
    }
}

impl Drop for ActiveFrameGuard {
    #[inline(always)]
    fn drop(&mut self) {
        set_active_frame(self.saved.0, self.saved.1, self.saved.2);
    }
}

/// Records the running frame's chunk and upvalue slice in constant-address cells.
/// Keeping them out of `Pin` removes three loop phis so TurboFan keeps `pc` in a register.
#[inline(always)]
pub(super) fn set_active_frame(body: usize, upvals: usize, upvals_len: u32) {
    ACTIVE_BODY.with(|cell| cell.set(body));
    ACTIVE_UPVALS.with(|cell| cell.set(upvals));
    ACTIVE_UPVALS_LEN.with(|cell| cell.set(upvals_len));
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

/// Returns the constant address of the thread-local VM slot for pointer-equality checks.
/// Shared by `run_bytecode` and any future helper specialized on the active slot.
#[inline(always)]
pub(crate) fn addr() -> *mut Vm {
    SLOT.with(|cell| cell.as_ptr().cast::<Vm>())
}

struct SwapGuard<'a> {
    caller: &'a mut Vm,
    slot: &'a mut Vm,
}

impl<'a> SwapGuard<'a> {
    #[inline(always)]
    fn enter(caller: &'a mut Vm, slot: &'a mut Vm) -> Self {
        core::mem::swap(caller, slot);
        Self { caller, slot }
    }
}

impl Drop for SwapGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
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
        atoms: AtomTable::new(),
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
        intrinsics: Intrinsics::default(),
        atom_prototype: Atom::PROTOTYPE,
        atom_constructor: Atom::CONSTRUCTOR,
        atom_then: Atom::THEN,
        intact_promise_protocol: None,
        array_iteration: None,
        regs: Vec::new(),
        regs_limit: 0,
        parked_gen: None,
        frames: Vec::new(),
        cold_frames: Vec::new(),
        handle_stack: Vec::new(),
        kept_targets: FxHashSet::default(),
        job_epoch: 0,
        global_object: None,
        globals: Vec::new(),
        global_index: FxHashMap::default(),
        hidden_globals: FxHashMap::default(),
        source_tables: Default::default(),
        installing_builtins: false,
        live_globals: FxHashMap::default(),
        global_cache: super::global_cache::GlobalCache::default(),
        open_upvals: Vec::new(),
        open_upvals_top: 0,
        open_by_upval: Vec::new(),
        natives: Vec::new(),
        native_objects: Vec::new(),
        host_roots: super::HostRoots::default(),
        #[cfg(feature = "intl")]
        shared_natives: Vec::new(),
        microtasks: std::collections::VecDeque::new(),
        host_microtasks: std::collections::VecDeque::new(),
        pending_error: None,
        pending_throw: None,
        pending_rejection: None,
        pending_thrown_value: None,
        pending_thrown_error: None,
        fuel: u64::MAX,
        work_remainder: 0,
        regex_work_remainder: 0,
        tier_up: super::TierUpState::default(),
        native_depth: 0,
        stack_base: 0,
        stack_weight: 0,
        tier_up_yields: 0,
        iterators: Vec::new(),
        proto_cache: super::ic::ProtoCache::empty(),
        name_lists: super::name_lists::NameLists::empty_placeholder(),
        constructor_shapes: super::instance_of::ConstructorShapes::default(),
        type_names: [None; super::ops::TYPE_NAMES.len()],
        private_names: super::private_ops::PrivateNames::default(),
        proposals: false,
        can_block: true,
        has_dynamic_binding: false,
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

/// Outlined outer swap path for `with_slot` so nested `ptr::eq` hits add no guard frame.
/// Falls back to running directly on `vm` if another realm currently holds the slot.
#[inline(never)]
fn with_slot_outer<R>(vm: &mut Vm, body: impl FnOnce(&mut Vm) -> R) -> R {
    SLOT.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let slot_vm = guard.get_or_insert_with(empty_placeholder);
            let lease = SwapGuard::enter(vm, slot_vm);
            return body(lease.slot);
        }
        body(vm)
    })
}

/// Swaps `vm` into the static slot for the outermost run, or falls back when busy.
/// Outlined so nested calls hitting `ptr::eq` add no guard frame to the 512-deep stack.
#[inline(never)]
fn run_outer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> RunStep {
    SLOT.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let slot_vm = guard.get_or_insert_with(empty_placeholder);
            let lease = SwapGuard::enter(vm, slot_vm);
            return lease.slot.run_u32(host);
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
}

#[cfg(test)]
mod tests {
    use super::{SLOT, Vm, active_body, empty_placeholder};
    use crate::host::HostHooks;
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
    }

    impl HostHooks<Vm> for CrossRealmHost {
        fn random_f64(&mut self) -> f64 {
            self.slot_was_busy = SLOT.with(|cell| cell.try_borrow_mut().is_err());
            let saved_body = active_body();
            let value = self
                .other
                .eval_value(
                    "let s = 0; for (let i = 1; i <= 10; i++) s += i; s",
                    &mut DefaultHost,
                )
                .expect("inner");
            self.inner_sum = value.as_i32();
            self.body_preserved = active_body() == saved_body;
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
        };
        let value = realm_a
            .eval_value(
                "(() => {
                   let x = 7;
                   const tag = 'outer';
                   const r = Math.random();
                   x += 3;
                   return tag + ':' + (r * 2) + ':' + x;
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
        assert!(SLOT.with(|cell| cell.try_borrow_mut().is_ok()));
        let value = realm
            .eval_value("keep + 1", &mut DefaultHost)
            .expect("keep");
        assert_eq!(value.as_i32(), Some(42));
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
