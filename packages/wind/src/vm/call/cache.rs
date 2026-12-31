// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::boxed::Box;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkArena, Entry, METHOD_LEN};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::start::Target;

const LEN: usize = 1024;
const MASK: usize = LEN - 1;

/// Bitmask and probe limit for the `METHOD_LEN`-entry inherited-method side table.
/// Aligned entries keep each target's epoch and code pointers within one cache line.
pub(crate) const METHOD_MASK: usize = METHOD_LEN - 1;
const METHOD_PROBE: usize = 8;

/// Cached inherited JS method target guarded by receiver shape, prototype epoch, and eviction.
/// The 64-byte aligned layout keeps validation fields in one line for monomorphic probes.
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

impl MethodEntry {
    const EMPTY: Self = Self {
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

const _: () = assert!(core::mem::size_of::<MethodEntry>() == 64);

/// Result of comparing a cached method slot with the receiver's current shape and prototype.
/// Distinguishes live matches, another live prototype for one shape, and stale entries.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MethodSlotState {
    SameLive,
    OtherLiveProto,
    StaleOrEvicted,
}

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

/// Direct-mapped cache of compiled plain chunks, skipping chunk-table indexing and body reads.
/// Holds raw chunk pointers; `chunks.evictions()` invalidates it and clones start empty.
pub(crate) struct CallCache {
    code_epoch: u32,
    entries: Option<Box<[CallEntry; LEN]>>,
    methods: Option<Box<[MethodEntry; METHOD_LEN]>>,
    refill_callee: Value,
}

impl CallCache {
    pub(crate) fn new() -> Self {
        Self {
            code_epoch: 0,
            entries: Some(Box::new([CallEntry::EMPTY; LEN])),
            methods: None,
            refill_callee: Value::EMPTY,
        }
    }

    /// Builds a zero-allocation placeholder cache for the static VM swap slot.
    /// Leaves the entries box unallocated until a real VM fills it on demand.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            code_epoch: 0,
            entries: None,
            methods: None,
            refill_callee: Value::EMPTY,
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
        self.refill_callee = Value::EMPTY;
        self.clear_methods();
    }

    /// Clears every cached method target after epoch reset or code eviction.
    /// Keeps the backing table allocated so later calls refill without reallocating.
    #[cold]
    #[inline(never)]
    pub(crate) fn clear_methods(&mut self) {
        if let Some(methods) = self.methods.as_deref_mut() {
            methods.fill(MethodEntry::EMPTY);
        }
    }

    /// Returns the lazy method-target table without allocating it on first access.
    /// Callers borrow entries directly to avoid copying 64-byte entries on hot paths.
    #[inline(always)]
    pub(crate) fn methods_ref(&self) -> Option<&[MethodEntry; METHOD_LEN]> {
        self.methods.as_deref()
    }

    /// Saves a refilled method callee when a depth safe point defers frame entry.
    /// Keeps `refill_proto_method` returning `PackedResume` with zero Wasm stack spills.
    #[inline(always)]
    pub(crate) fn set_refill_callee(&mut self, callee: Value) {
        self.refill_callee = callee;
    }

    /// Takes any deferred callee recorded by a monomorphic refill safe point.
    /// Always resets the slot to `Value::EMPTY` so later misses never read stale state.
    #[inline(always)]
    pub(crate) fn take_refill_callee(&mut self) -> Value {
        core::mem::replace(&mut self.refill_callee, Value::EMPTY)
    }

    /// Classifies a cached method slot against the live shape and prototype epochs.
    /// Outlined because multi-prototype demotion only runs on cold refills.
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
        let Some(entries) = self.methods.as_deref() else {
            return MethodSlotState::StaleOrEvicted;
        };
        let cached = &entries[slot & METHOD_MASK];
        let expected_word0 = u64::from(shape.0) | (u64::from(proto.raw()) << 32);
        let atom_epoch = (u64::from(proto_epoch) << 32) | u64::from(atom.0);
        if cached.atom_epoch == atom_epoch && cached.code_epoch == code_epoch {
            if cached.expected_word0 == expected_word0 {
                MethodSlotState::SameLive
            } else if cached.expected_word0 as u32 == shape.0 {
                MethodSlotState::OtherLiveProto
            } else {
                MethodSlotState::StaleOrEvicted
            }
        } else {
            MethodSlotState::StaleOrEvicted
        }
    }

    /// Overwrites a specific method slot only when it is empty, the same key, or stale.
    /// Returns false when another live prototype owns the slot, preventing ping-pong.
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
        let expected_word0 = u64::from(shape.0) | (u64::from(proto.raw()) << 32);
        let atom_epoch = (u64::from(proto_epoch) << 32) | u64::from(atom.0);
        let entries = self
            .methods
            .get_or_insert_with(|| Box::new([MethodEntry::EMPTY; METHOD_LEN]));
        let entry = &mut entries[slot & METHOD_MASK];
        let same = entry.expected_word0 == expected_word0 && entry.atom_epoch as u32 == atom.0;
        let stale =
            (entry.atom_epoch >> 32) != u64::from(proto_epoch) || entry.code_epoch != code_epoch;
        if entry.expected_word0 != u64::MAX && !same && !stale {
            return false;
        }
        *entry = MethodEntry {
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

    /// Probes the hashed method table for a matching or reusable slot and records the target.
    /// Outlined so the monomorphic call fast path keeps its code small and spill-free.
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
        let mixed = shape.0.wrapping_mul(0x9E37_79B1)
            ^ proto.raw().wrapping_mul(0x85EB_CA6B)
            ^ atom.0.wrapping_mul(0xC2B2_AE35);
        let base = ((mixed ^ (mixed >> 16)) as usize) & METHOD_MASK;
        let expected_word0 = u64::from(shape.0) | (u64::from(proto.raw()) << 32);
        let atom_epoch = (u64::from(proto_epoch) << 32) | u64::from(atom.0);
        let entries = self
            .methods
            .get_or_insert_with(|| Box::new([MethodEntry::EMPTY; METHOD_LEN]));
        let mut chosen = base;
        let mut fallback = None;
        let mut found = false;
        for probe in 0..METHOD_PROBE {
            let slot = (base + probe) & METHOD_MASK;
            let entry = &entries[slot];
            if entry.expected_word0 == expected_word0 && entry.atom_epoch as u32 == atom.0 {
                chosen = slot;
                found = true;
                break;
            }
            if fallback.is_none()
                && (entry.expected_word0 == u64::MAX
                    || (entry.atom_epoch >> 32) != u64::from(proto_epoch)
                    || entry.code_epoch != code_epoch)
            {
                fallback = Some(slot);
            }
        }
        if !found && let Some(slot) = fallback {
            chosen = slot;
        }
        entries[chosen] = MethodEntry {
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

    // Overwrites a specific method slot with a `Function.prototype.apply` sentinel entry.
    // Shares the same live-prototype guard as `record_method_at` to avoid slot ping-pong.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_apply_method_at(
        &mut self,
        slot: usize,
        shape: ShapeId,
        proto: ObjectId,
        atom: Atom,
        proto_epoch: u32,
        code_epoch: u32,
        apply_fn: ObjectId,
    ) -> bool {
        let expected_word0 = u64::from(shape.0) | (u64::from(proto.raw()) << 32);
        let atom_epoch = (u64::from(proto_epoch) << 32) | u64::from(atom.0);
        let entries = self
            .methods
            .get_or_insert_with(|| Box::new([MethodEntry::EMPTY; METHOD_LEN]));
        let entry = &mut entries[slot & METHOD_MASK];
        let same = entry.expected_word0 == expected_word0 && entry.atom_epoch as u32 == atom.0;
        let stale =
            (entry.atom_epoch >> 32) != u64::from(proto_epoch) || entry.code_epoch != code_epoch;
        if entry.expected_word0 != u64::MAX && !same && !stale {
            return false;
        }
        *entry = MethodEntry {
            expected_word0,
            atom_epoch,
            entry: Entry::from_raw(0),
            body: 0,
            code: 0,
            upvals: 0,
            upvals_len: 0,
            code_epoch,
            chunk: None,
            closure: Some(apply_fn),
            #[cfg(target_pointer_width = "32")]
            _pad: [0; 3],
        };
        true
    }

    // Probes the hashed method table and records a `Function.prototype.apply` sentinel.
    // Lets `f.apply(...)` stay on `ProtoMethod` without altering the JS-method hit path.
    #[cold]
    #[inline(never)]
    pub(crate) fn record_apply_method(
        &mut self,
        shape: ShapeId,
        proto: ObjectId,
        atom: Atom,
        proto_epoch: u32,
        code_epoch: u32,
        apply_fn: ObjectId,
    ) -> u32 {
        let mixed = shape.0.wrapping_mul(0x9E37_79B1)
            ^ proto.raw().wrapping_mul(0x85EB_CA6B)
            ^ atom.0.wrapping_mul(0xC2B2_AE35);
        let base = ((mixed ^ (mixed >> 16)) as usize) & METHOD_MASK;
        let expected_word0 = u64::from(shape.0) | (u64::from(proto.raw()) << 32);
        let atom_epoch = (u64::from(proto_epoch) << 32) | u64::from(atom.0);
        let entries = self
            .methods
            .get_or_insert_with(|| Box::new([MethodEntry::EMPTY; METHOD_LEN]));
        let mut chosen = base;
        let mut fallback = None;
        let mut found = false;
        for probe in 0..METHOD_PROBE {
            let slot = (base + probe) & METHOD_MASK;
            let entry = &entries[slot];
            if entry.expected_word0 == expected_word0 && entry.atom_epoch as u32 == atom.0 {
                chosen = slot;
                found = true;
                break;
            }
            if fallback.is_none()
                && (entry.expected_word0 == u64::MAX
                    || (entry.atom_epoch >> 32) != u64::from(proto_epoch)
                    || entry.code_epoch != code_epoch)
            {
                fallback = Some(slot);
            }
        }
        if !found && let Some(slot) = fallback {
            chosen = slot;
        }
        entries[chosen] = MethodEntry {
            expected_word0,
            atom_epoch,
            entry: Entry::from_raw(0),
            body: 0,
            code: 0,
            upvals: 0,
            upvals_len: 0,
            code_epoch,
            chunk: None,
            closure: Some(apply_fn),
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
