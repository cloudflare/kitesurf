// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::boxed::Box;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkArena, Entry};
use crate::value::{ChunkId, ObjectId, ShapeId};
use super::super_call::{
    DERIVED_CACHE_ENTRIES, DerivedCtorEntry, FIELD_INIT_PLAN_ENTRIES, FieldInitPlan,
    NEW_TARGET_CACHE_ENTRIES, SuperCtorEntry, SuperFlatPlan,
};
use super::start::Target;

const LEN: usize = 1024;
const MASK: usize = LEN - 1;

pub(crate) use crate::platform::PairPtr;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct CallEntry {
    pub(super) key: u64,
    pub(super) entry: Entry,
    body_code: crate::platform::PaddedPairPtr,
}

const _: () = assert!(core::mem::size_of::<CallEntry>() == 32);

impl CallEntry {
    const EMPTY: Self = Self {
        key: 0,
        entry: Entry::from_raw(0),
        body_code: crate::platform::PaddedPairPtr::EMPTY,
    };

    #[inline(always)]
    pub(super) const fn body(self) -> usize {
        self.body_code.lo()
    }

    #[inline(always)]
    pub(super) const fn code(self) -> usize {
        self.body_code.hi()
    }
}

pub(crate) const METHOD_LEN: usize = 512;
pub(crate) const METHOD_MASK: usize = METHOD_LEN - 1;
const METHOD_PROBE: usize = 8;

/// One cache-line target record for a monomorphic inherited JS method call.
/// Validated by receiver word0, atom plus proto epoch, and chunk eviction epoch.
#[cfg_attr(not(target_arch = "wasm32"), repr(C, align(64)))]
#[cfg_attr(target_arch = "wasm32", repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct MethodEntry {
    pub(crate) expected_word0: u64,
    pub(crate) atom_epoch: u64,
    pub(crate) entry: Entry,
    pub(crate) body: usize,
    pub(crate) code: usize,
    pub(crate) upvals: usize,
    pub(crate) upvals_len: u32,
    pub(crate) code_epoch: u32,
    pub(crate) chunk: Option<ChunkId>,
    pub(crate) closure: Option<ObjectId>,
    #[cfg(target_pointer_width = "32")]
    _pad: [u32; 3],
}

const _: () = assert!(core::mem::size_of::<MethodEntry>() == 64);

impl MethodEntry {
    pub(crate) const EMPTY: Self = Self {
        expected_word0: u64::MAX,
        atom_epoch: u64::MAX,
        entry: Entry::from_raw(0),
        body: 0,
        code: 0,
        upvals: 0,
        upvals_len: 0,
        code_epoch: u32::MAX,
        chunk: None,
        closure: None,
        #[cfg(target_pointer_width = "32")]
        _pad: [0; 3],
    };
}

/// Classifies an existing `ProtoMethod` slot on a slow-path miss.
/// Distinguishes a second live prototype from GC or prototype invalidation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MethodSlotState {
    SameLive,
    OtherLiveProto,
    StaleOrEvicted,
}

/// Direct-mapped cache of compiled plain chunks, skipping chunk-table indexing and body reads.
/// Holds raw chunk pointers; `chunks.evictions()` invalidates it and clones start empty.
pub(crate) struct CallCache {
    code_epoch: u32,
    #[cfg(not(feature = "gc_zeal"))]
    has_init_only_ctors: bool,
    entries: Option<Box<[CallEntry; LEN]>>,
    methods: Option<Box<[MethodEntry; METHOD_LEN]>>,
    derived_ctors: Option<Box<[DerivedCtorEntry; DERIVED_CACHE_ENTRIES]>>,
    super_ctors: Option<Box<[SuperCtorEntry; DERIVED_CACHE_ENTRIES]>>,
    super_flat: Option<Box<[SuperFlatPlan; DERIVED_CACHE_ENTRIES]>>,
    field_init_plans: Option<Box<[FieldInitPlan; FIELD_INIT_PLAN_ENTRIES]>>,
    new_target_trivial: Option<Box<[u64; NEW_TARGET_CACHE_ENTRIES]>>,
}

impl CallCache {
    /// Keeps the method target table unallocated until a monomorphic JS method caches.
    /// Avoids charging 32 KiB to short-lived or code-load VMs that never fill a method site.
    pub(crate) fn new() -> Self {
        Self {
            code_epoch: 0,
            #[cfg(not(feature = "gc_zeal"))]
            has_init_only_ctors: false,
            entries: Some(Box::new([CallEntry::EMPTY; LEN])),
            methods: None,
            derived_ctors: None,
            super_ctors: None,
            super_flat: None,
            field_init_plans: None,
            new_target_trivial: None,
        }
    }

    /// Builds a zero-allocation placeholder cache for the static VM swap slot.
    /// Leaves the entries box unallocated until a real VM fills it on demand.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            code_epoch: 0,
            #[cfg(not(feature = "gc_zeal"))]
            has_init_only_ctors: false,
            entries: None,
            methods: None,
            derived_ctors: None,
            super_ctors: None,
            super_flat: None,
            field_init_plans: None,
            new_target_trivial: None,
        }
    }

    /// Empties cached chunk pointers when code is swapped out or freed.
    /// Keeps the backing table allocated so later calls refill without reallocating.
    #[cold]
    #[inline(never)]
    pub(crate) fn clear(&mut self) {
        if let Some(entries) = self.entries.as_deref_mut() {
            entries.fill(CallEntry::EMPTY);
        }
        self.code_epoch = 0;
        self.clear_methods();
    }

    /// Clears cached monomorphic method targets when code or prototype epochs reset.
    /// Keeps the backing table allocated so subsequent misses refill without allocating.
    #[cold]
    #[inline(never)]
    pub(crate) fn clear_methods(&mut self) {
        if let Some(methods) = self.methods.as_deref_mut() {
            methods.fill(MethodEntry::EMPTY);
        }
        if let Some(derived) = self.derived_ctors.as_deref_mut() {
            derived.fill(DerivedCtorEntry::EMPTY);
        }
        if let Some(supers) = self.super_ctors.as_deref_mut() {
            supers.fill(SuperCtorEntry::EMPTY);
        }
        if let Some(plans) = self.field_init_plans.as_deref_mut() {
            plans.fill(FieldInitPlan::EMPTY);
        }
        if let Some(trivial) = self.new_target_trivial.as_deref_mut() {
            trivial.fill(0);
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            self.has_init_only_ctors = false;
        }
    }

    #[inline(always)]
    pub(super) fn has_derived_ctors(&self) -> bool {
        self.derived_ctors.is_some()
    }

    #[inline(always)]
    pub(super) fn derived_ctors(&self) -> Option<&[DerivedCtorEntry; DERIVED_CACHE_ENTRIES]> {
        self.derived_ctors.as_deref()
    }

    pub(super) fn derived_ctors_mut(&mut self) -> &mut [DerivedCtorEntry; DERIVED_CACHE_ENTRIES] {
        self.derived_ctors
            .get_or_insert_with(|| Box::new([DerivedCtorEntry::EMPTY; DERIVED_CACHE_ENTRIES]))
    }

    #[inline(always)]
    pub(super) fn has_super_ctors(&self) -> bool {
        self.super_ctors.is_some()
    }

    #[inline(always)]
    pub(super) fn super_ctors(&self) -> Option<&[SuperCtorEntry; DERIVED_CACHE_ENTRIES]> {
        self.super_ctors.as_deref()
    }

    pub(super) fn super_ctors_mut(&mut self) -> &mut [SuperCtorEntry; DERIVED_CACHE_ENTRIES] {
        self.super_ctors
            .get_or_insert_with(|| Box::new([SuperCtorEntry::EMPTY; DERIVED_CACHE_ENTRIES]))
    }

    pub(super) fn super_ctors_opt_mut(
        &mut self,
    ) -> Option<&mut [SuperCtorEntry; DERIVED_CACHE_ENTRIES]> {
        self.super_ctors.as_deref_mut()
    }

    pub(super) fn super_flat(&self) -> Option<&[SuperFlatPlan; DERIVED_CACHE_ENTRIES]> {
        self.super_flat.as_deref()
    }

    pub(super) fn super_flat_mut(&mut self) -> &mut [SuperFlatPlan; DERIVED_CACHE_ENTRIES] {
        self.super_flat
            .get_or_insert_with(|| Box::new([SuperFlatPlan::EMPTY; DERIVED_CACHE_ENTRIES]))
    }

    #[inline(always)]
    pub(super) fn field_init_plans(&self) -> Option<&[FieldInitPlan; FIELD_INIT_PLAN_ENTRIES]> {
        self.field_init_plans.as_deref()
    }

    pub(super) fn field_init_plans_mut(&mut self) -> &mut [FieldInitPlan; FIELD_INIT_PLAN_ENTRIES] {
        self.field_init_plans
            .get_or_insert_with(|| Box::new([FieldInitPlan::EMPTY; FIELD_INIT_PLAN_ENTRIES]))
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(super) fn has_init_only_ctors(&self) -> bool {
        self.has_init_only_ctors
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(super) fn note_init_only_ctor(&mut self) {
        self.has_init_only_ctors = true;
    }

    #[inline(always)]
    pub(super) fn new_target_trivial(&self) -> Option<&[u64; NEW_TARGET_CACHE_ENTRIES]> {
        self.new_target_trivial.as_deref()
    }

    pub(super) fn new_target_trivial_mut(&mut self) -> &mut [u64; NEW_TARGET_CACHE_ENTRIES] {
        self.new_target_trivial
            .get_or_insert_with(|| Box::new([0; NEW_TARGET_CACHE_ENTRIES]))
    }

    /// Drops derived constructor and `super(...)` entries targeting `proto` on slab growth.
    /// Keeps unrelated subclasses cached while ensuring grown prototypes allocate larger cells.
    #[cold]
    #[inline(never)]
    pub(super) fn clear_derived_for_proto(&mut self, proto: ObjectId) {
        let target = crate::value::Value::from_object(proto).to_bits();
        if let Some(derived) = self.derived_ctors.as_deref_mut() {
            for entry in derived.iter_mut() {
                if entry.proto_bits == target {
                    *entry = DerivedCtorEntry::EMPTY;
                }
            }
        }
        if let Some(supers) = self.super_ctors.as_deref_mut() {
            for entry in supers.iter_mut() {
                if entry.proto_bits == target {
                    *entry = SuperCtorEntry::EMPTY;
                }
            }
        }
    }

    #[inline(always)]
    pub(crate) fn methods_ref(&self) -> Option<&[MethodEntry; METHOD_LEN]> {
        self.methods.as_deref()
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn method_slot_state(
        &self,
        slot: usize,
        atom: Atom,
        shape: ShapeId,
        proto: ObjectId,
        proto_epoch: u32,
        code_epoch: u32,
    ) -> MethodSlotState {
        let Some(methods) = self.methods.as_deref() else {
            return MethodSlotState::StaleOrEvicted;
        };
        let cached = &methods[slot & METHOD_MASK];
        let atom_epoch = (u64::from(proto_epoch) << 32) | u64::from(atom.0);
        if cached.atom_epoch == atom_epoch
            && cached.code_epoch == code_epoch
            && (cached.expected_word0 as u32) == shape.0
        {
            if (cached.expected_word0 >> 32) as u32 == proto.raw() {
                return MethodSlotState::SameLive;
            }
            return MethodSlotState::OtherLiveProto;
        }
        MethodSlotState::StaleOrEvicted
    }

    /// Refreshes `slot` in place when it is empty, stale, or already owned by this key.
    /// Returns `false` if another live key holds `slot`, so the caller falls back to probing.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_method_at(
        &mut self,
        slot: usize,
        shape: ShapeId,
        proto: ObjectId,
        atom: Atom,
        proto_epoch: u32,
        code_epoch: u32,
        target: Target,
    ) -> bool {
        let methods = self
            .methods
            .get_or_insert_with(|| Box::new([MethodEntry::EMPTY; METHOD_LEN]));
        let idx = slot & METHOD_MASK;
        let expected_word0 = u64::from(shape.0) | (u64::from(proto.raw()) << 32);
        let atom_epoch = (u64::from(proto_epoch) << 32) | u64::from(atom.0);
        let existing = &methods[idx];
        let reusable = existing.expected_word0 == u64::MAX
            || (existing.expected_word0 == expected_word0
                && (existing.atom_epoch as u32) == atom.0)
            || (existing.atom_epoch >> 32) as u32 != proto_epoch
            || existing.code_epoch != code_epoch;
        if !reusable {
            return false;
        }
        methods[idx] = MethodEntry {
            expected_word0,
            atom_epoch,
            entry: target.entry,
            body: target.body,
            code: target.code,
            upvals: target.upvals,
            upvals_len: target.upvals_len,
            code_epoch,
            chunk: Some(target.chunk),
            closure: Some(target.closure),
            #[cfg(target_pointer_width = "32")]
            _pad: [0; 3],
        };
        true
    }

    /// Stores a plain inherited method target using 8-way probing on the cold path.
    /// Deduplicates identical receiver/prototype/name keys so multiple sites share one line.
    #[cold]
    #[inline(never)]
    pub(crate) fn record_method(
        &mut self,
        shape: ShapeId,
        proto: ObjectId,
        atom: Atom,
        proto_epoch: u32,
        code_epoch: u32,
        target: Target,
    ) -> u32 {
        let methods = self
            .methods
            .get_or_insert_with(|| Box::new([MethodEntry::EMPTY; METHOD_LEN]));
        let expected_word0 = u64::from(shape.0) | (u64::from(proto.raw()) << 32);
        let atom_epoch = (u64::from(proto_epoch) << 32) | u64::from(atom.0);
        let mixed = shape.0.wrapping_mul(0x9E37_79B1)
            ^ proto.raw().wrapping_mul(0x85EB_CA6B)
            ^ atom.0.wrapping_mul(0xC2B2_AE35);
        let base = ((mixed ^ (mixed >> 16)) as usize) & METHOD_MASK;
        let mut chosen = base;
        let mut free_slot = None;
        for step in 0..METHOD_PROBE {
            let idx = (base + step) & METHOD_MASK;
            let existing = &methods[idx];
            if existing.expected_word0 == expected_word0 && (existing.atom_epoch as u32) == atom.0 {
                chosen = idx;
                free_slot = None;
                break;
            }
            if free_slot.is_none()
                && (existing.expected_word0 == u64::MAX
                    || (existing.atom_epoch >> 32) as u32 != proto_epoch
                    || existing.code_epoch != code_epoch)
            {
                free_slot = Some(idx);
            }
        }
        if let Some(idx) = free_slot {
            chosen = idx;
        }
        methods[chosen] = MethodEntry {
            expected_word0,
            atom_epoch,
            entry: target.entry,
            body: target.body,
            code: target.code,
            upvals: target.upvals,
            upvals_len: target.upvals_len,
            code_epoch,
            chunk: Some(target.chunk),
            closure: Some(target.closure),
            #[cfg(target_pointer_width = "32")]
            _pad: [0; 3],
        };
        chosen as u32
    }
}

impl Clone for CallCache {
    fn clone(&self) -> Self {
        Self::new()
    }
}

#[inline(always)]
pub(super) fn lookup(
    chunks: &mut ChunkArena,
    cache: &mut CallCache,
    chunk: ChunkId,
) -> Option<CallEntry> {
    let raw = chunk.0.get();
    let slot = (raw as usize) & MASK;
    let key = (u64::from(chunks.evictions()) << 32) | u64::from(raw);
    if let Some(entries) = cache.entries.as_deref() {
        let cached = entries[slot];
        if cached.key == key {
            return Some(cached);
        }
    }
    if !fill(chunks, cache, chunk, slot, key) {
        return None;
    }
    Some(cache.entries.as_deref()?[slot])
}

#[cold]
#[inline(never)]
fn fill(
    chunks: &mut ChunkArena,
    cache: &mut CallCache,
    chunk: ChunkId,
    slot: usize,
    key: u64,
) -> bool {
    let evictions = chunks.evictions();
    if evictions == u32::MAX {
        return false;
    }
    let Some((entry, body)) = chunks
        .get_mut(chunk)
        .and_then(|c| c.enter(Entry::CALLS | Entry::ASYNC_SYNC))
    else {
        return false;
    };
    if body.lazy_id().is_some() {
        return false;
    }
    let filled = CallEntry {
        key,
        entry,
        body_code: crate::platform::PaddedPairPtr::new(
            core::ptr::from_ref(body).expose_provenance(),
            body.code.as_ptr().expose_provenance(),
        ),
    };
    let entries = cache
        .entries
        .get_or_insert_with(|| Box::new([CallEntry::EMPTY; LEN]));
    if cache.code_epoch != evictions {
        entries.fill(CallEntry::EMPTY);
        cache.code_epoch = evictions;
    }
    entries[slot] = filled;
    true
}

#[cfg(test)]
mod tests {
    use crate::{Engine, eval_fresh};

    #[test]
    fn chunk_cache_handles_fresh_closures_eviction_lazy_and_clone() {
        let mut engine = Engine::new().expect("engine");
        let fresh = engine
            .eval_script(
                "(() => {
                    let s = 0;
                    for (let i = 0; i < 40; i++) {
                        const a = () => i;
                        const b = function (x) { return x + 1 };
                        s += a() + b(i);
                    }
                    return s;
                })()",
            )
            .expect("fresh");
        assert_eq!(fresh, "1600");

        let call_fast = eval_fresh(
            "(() => {
                function sloppy(a) {
                    const self = this === globalThis ? 'g' : typeof this + ':' + this;
                    return [self, a].join();
                }
                function strict(a) { 'use strict'; return [String(this), a].join() }
                class C {}
                const errs = [];
                try { C.call({}) } catch (e) { errs.push(e.name) }
                try { Function.prototype.call.call(1) } catch (e) { errs.push(e.name) }
                return [
                    sloppy.call(),
                    sloppy.call(null, 3),
                    sloppy.call('s', 4),
                    strict.call(),
                    strict.call(null, 5),
                    strict.call({ v: 1 }, 6, 7),
                    errs.join(),
                ].join('|');
            })()",
        )
        .expect("fn.call");
        assert_eq!(
            call_fast,
            "g,|g,3|object:s,4|undefined,|null,5|[object Object],6|TypeError,TypeError"
        );

        engine
            .eval_script("function keep(x) { return x + 7 } keep(1); keep(2);")
            .expect("keep");
        let cloned = engine.realm().vm.clone();
        assert_eq!(cloned.call_cache.code_epoch, 0);
        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(engine.eval_script("keep(3)").expect("refill"), "10");

        let mut lazy = Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation_forced();
        assert_eq!(
            lazy.eval_script("function f(x) { return x * 2 } f(3) + f.call(null, 4)")
                .expect("lazy"),
            "14"
        );
    }

    #[test]
    fn call_cache_handles_more_than_256_distinct_functions_and_eviction() {
        let mut engine = Engine::new().expect("engine");
        let total = engine
            .eval_script(
                "(() => {
                    const fns = [];
                    for (let i = 0; i < 300; i++) {
                        fns.push(new Function('x', 'return x + ' + i));
                    }
                    let sum = 0;
                    for (let r = 0; r < 3; r++) {
                        for (let i = 0; i < fns.length; i++) sum += fns[i](1);
                    }
                    return sum;
                })()",
            )
            .expect("300 functions");
        assert_eq!(total, "135450");
        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(
            engine
                .eval_script("(() => { function add(x) { return x + 9 } return add(3) })()")
                .expect("after eviction"),
            "12"
        );
    }
}
