// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::compiler::bytecode::Entry;
use crate::value::ChunkId;

use super::super::Vm;

const LEN: usize = 1024;
const MASK: usize = LEN - 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct CallEntry {
    pub(super) key: u64,
    pub(super) entry: Entry,
    pub(super) body: usize,
    pub(super) code: usize,
    #[cfg(target_pointer_width = "32")]
    _pad: [u32; 2],
}

const _: () = assert!(core::mem::size_of::<CallEntry>() == 32);

impl CallEntry {
    const EMPTY: Self = Self {
        key: 0,
        entry: Entry::from_raw(0),
        body: 0,
        code: 0,
        #[cfg(target_pointer_width = "32")]
        _pad: [0; 2],
    };
}

/// Direct-mapped cache of compiled plain chunks, skipping chunk-table indexing and body reads.
/// Holds raw chunk pointers; `chunks.evictions()` invalidates it and clones start empty.
pub(crate) struct CallCache {
    code_epoch: u32,
    entries: Option<Box<[CallEntry; LEN]>>,
}

impl CallCache {
    pub(crate) fn new() -> Self {
        Self {
            code_epoch: 0,
            entries: Some(Box::new([CallEntry::EMPTY; LEN])),
        }
    }

    /// Builds a zero-allocation placeholder cache for the static VM swap slot.
    /// Leaves the entries box unallocated until a real VM fills it on demand.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            code_epoch: 0,
            entries: None,
        }
    }
}

impl Clone for CallCache {
    fn clone(&self) -> Self {
        Self::new()
    }
}

#[inline(always)]
pub(super) fn lookup(vm: &mut Vm, chunk: ChunkId) -> Option<CallEntry> {
    let raw = chunk.0.get();
    let slot = (raw as usize) & MASK;
    let key = (u64::from(vm.chunks.evictions()) << 32) | u64::from(raw);
    if let Some(entries) = vm.call_cache.entries.as_deref() {
        let cached = entries[slot];
        if cached.key == key {
            return Some(cached);
        }
    }
    fill(vm, chunk, slot, key)
}

#[cold]
#[inline(never)]
fn fill(vm: &mut Vm, chunk: ChunkId, slot: usize, key: u64) -> Option<CallEntry> {
    let evictions = vm.chunks.evictions();
    let (entry, body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|c| c.enter(Entry::CALLS | Entry::ASYNC_SYNC))?;
    if body.lazy_id().is_some() {
        return None;
    }
    let filled = CallEntry {
        key,
        entry,
        body: core::ptr::from_ref(body).expose_provenance(),
        code: body.code.as_ptr().expose_provenance(),
        #[cfg(target_pointer_width = "32")]
        _pad: [0; 2],
    };
    let entries = vm
        .call_cache
        .entries
        .get_or_insert_with(|| Box::new([CallEntry::EMPTY; LEN]));
    if vm.call_cache.code_epoch != evictions {
        entries.fill(CallEntry::EMPTY);
        vm.call_cache.code_epoch = evictions;
    }
    entries[slot] = filled;
    Some(filled)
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
