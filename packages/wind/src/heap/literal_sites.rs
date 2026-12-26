// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-site slab-class learning for `Opcode::NewObject` literals.
//! Settled sites rewrite their bytecode operand and leave this map empty.

use rustc_hash::FxHashMap;

use super::{Heap, SLAB_CLASSES, SlabClass};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::CallFrame;

/// Marks a `NewObject` operand that samples final sizes, or presizes a literal when the
/// low 12 bits hold a property count. Cleared when the instruction is patched in place.
pub(crate) const NEW_OBJECT_LEARN: u16 = 1 << 12;

/// Low 12 bits of `NewObject`: template shape, or property count with `NEW_OBJECT_LEARN`.
pub(crate) const NEW_OBJECT_LOW_MASK: u16 = 0x0FFF;

const SAMPLES: u8 = 8;
const MAX_SITES: usize = 2048;

/// Cell plus doubling-overflow byte cost (plus 8 B overflow penalty) per `(class, need)`.
/// Picks the cheapest class for the observed samples while avoiding unnecessary overflows.
const COST: [[u16; SLAB_CLASSES]; SLAB_CLASSES] = [
    [32, 72, 72, 104, 104],
    [48, 48, 88, 88, 120],
    [64, 64, 64, 104, 104],
    [80, 80, 80, 80, 120],
    [96, 96, 96, 96, 96],
];

#[derive(Clone, Copy, Default, Debug)]
struct LiteralSite {
    last: Option<ObjectId>,
    last_depth: u16,
    last_reg_base: u32,
    counts: [u8; SLAB_CLASSES],
    samples: u8,
}

/// Weak table of active learning sites keyed by `(chunk, ipc)`.
/// Boxed on `Heap` and cleared on clone so empty or settled heaps pay one null check.
#[derive(Default, Debug)]
pub(crate) struct LiteralSites {
    sites: FxHashMap<(ChunkId, u32), LiteralSite>,
}

/// Outcome of observing one `NewObject` execution at a learning site.
#[derive(Clone, Copy)]
pub(crate) enum SiteOutcome {
    Learn,
    Nested,
    Settled(SlabClass),
}

impl LiteralSites {
    fn remove(&mut self, key: (ChunkId, u32)) {
        self.sites.remove(&key);
    }

    fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }

    fn record_last(&mut self, key: (ChunkId, u32), id: ObjectId, depth: u16, reg_base: u32) {
        if self.sites.len() >= MAX_SITES && !self.sites.contains_key(&key) {
            // Drop cold one-shot entries so hot sites in large bundles can still settle.
            self.sites.retain(|_, site| site.samples >= 2);
            if self.sites.len() >= MAX_SITES {
                self.sites.clear();
            }
        }
        let site = self.sites.entry(key).or_default();
        site.last = Some(id);
        site.last_depth = depth;
        site.last_reg_base = reg_base;
    }

    fn drop_dead_chunks(&mut self, is_live: impl Fn(ChunkId) -> bool) {
        if !self.sites.is_empty() {
            self.sites.retain(|&(chunk, _), _| is_live(chunk));
        }
    }
}

fn outer_frame_active(
    frames: &[CallFrame],
    chunk: ChunkId,
    site: &LiteralSite,
    depth: u16,
) -> bool {
    if depth <= site.last_depth || site.last_depth == 0 {
        return false;
    }
    frames
        .get(usize::from(site.last_depth - 1))
        .is_some_and(|frame| frame.chunk() == chunk && frame.reg_base() == site.last_reg_base)
}

pub(crate) fn observe_site(
    heap: &mut Heap,
    frames: &[CallFrame],
    key: (ChunkId, u32),
    init_class: SlabClass,
    depth: u16,
) -> SiteOutcome {
    let Some(site) = heap
        .literal_sites
        .as_ref()
        .and_then(|table| table.sites.get(&key).copied())
    else {
        return SiteOutcome::Learn;
    };
    let mut updated = site;
    if let Some(prev) = updated.last {
        if outer_frame_active(frames, key.0, &updated, depth) {
            return SiteOutcome::Nested;
        }
        updated.last = None;
        add_sample(heap, &mut updated, prev);
        if let Some(table) = heap.literal_sites.as_mut()
            && let Some(slot) = table.sites.get_mut(&key)
        {
            *slot = updated;
        }
    }
    if !is_settled(&updated) {
        return SiteOutcome::Learn;
    }
    let min_class = if init_class == SlabClass::Class1 {
        SlabClass::Class1
    } else {
        SlabClass::Class0
    };
    SiteOutcome::Settled(pick_class(updated.counts, min_class))
}

pub(crate) fn record_site_last(
    heap: &mut Heap,
    key: (ChunkId, u32),
    id: ObjectId,
    depth: u16,
    reg_base: u32,
) {
    let table = heap
        .literal_sites
        .get_or_insert_with(|| Box::new(LiteralSites::default()));
    table.record_last(key, id, depth, reg_base);
}

pub(crate) fn remove_site(heap: &mut Heap, key: (ChunkId, u32)) {
    let Some(table) = heap.literal_sites.as_mut() else {
        return;
    };
    table.remove(key);
    if table.is_empty() {
        heap.literal_sites = None;
    }
}

fn sample_class(heap: &Heap, id: ObjectId) -> SlabClass {
    let shape = heap.shape_of(id);
    if shape == ShapeId::EMPTY || shape == ShapeId::DICT {
        return SlabClass::Class0;
    }
    let Some(data) = heap.shapes.shape(shape).filter(|_| shape.is_dynamic()) else {
        return SlabClass::Class0;
    };
    let count = data.prop_count();
    // Objects above eight properties overflow Class3 anyway, so Class2 avoids 32 B of cell bloat.
    if count > 8 {
        return SlabClass::Class2;
    }
    SlabClass::for_prop_count(count)
}

fn add_sample(heap: &Heap, site: &mut LiteralSite, id: ObjectId) {
    if site.samples < SAMPLES {
        let need = sample_class(heap, id).index();
        site.counts[need] = site.counts[need].saturating_add(1);
        site.samples += 1;
    }
}

fn is_settled(site: &LiteralSite) -> bool {
    site.samples >= SAMPLES
}

fn pick_class(counts: [u8; SLAB_CLASSES], min_class: SlabClass) -> SlabClass {
    let start = min_class.index();
    let mut best = start;
    let mut best_cost = u32::MAX;
    for (cand, row) in COST.iter().enumerate().skip(start) {
        let cost: u32 = counts
            .iter()
            .enumerate()
            .map(|(need, &n)| u32::from(n) * u32::from(row[need]))
            .sum();
        if cost <= best_cost {
            best_cost = cost;
            best = cand;
        }
    }
    SlabClass::from_u8(best as u8).unwrap_or(min_class)
}

/// Samples objects about to be swept and clears their weak ids before reuse.
/// Surviving objects stay tracked until the site's next execution or a later sweep.
pub(crate) fn harvest_dead_literal_sites(heap: &mut Heap) {
    let Some(mut table) = heap.literal_sites.take() else {
        return;
    };
    for site in table.sites.values_mut() {
        let Some(id) = site.last else {
            continue;
        };
        if !heap.is_settled(Value::from_object(id)) {
            add_sample(heap, site, id);
            site.last = None;
        }
    }
    heap.literal_sites = Some(table);
}

pub(crate) fn drop_dead_literal_chunks(heap: &mut Heap, is_live: impl Fn(ChunkId) -> bool) {
    let Some(table) = heap.literal_sites.as_mut() else {
        return;
    };
    table.drop_dead_chunks(is_live);
    if table.is_empty() {
        heap.literal_sites = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::{Opcode, decode_bx, decode_op};
    use crate::value::{ChunkId, ObjectId};
    use crate::{DefaultHost, Engine};

    fn object(engine: &mut Engine, name: &str) -> ObjectId {
        engine
            .eval_value(&format!("globalThis.{name}"))
            .expect("value")
            .as_object()
            .expect("object")
    }

    #[test]
    fn empty_literal_learns_all_classes_and_caps_above_eight() {
        let mut engine = Engine::new().expect("engine");
        let script = "
            function f0() { return {}; }
            function f1() { const o = {}; o.a = 1; return o; }
            function f2() { const o = {}; o.a = 1; o.b = 2; o.c = 3; return o; }
            function f3() { const o = {}; o.a=1; o.b=2; o.c=3; o.d=4; o.e=5; o.f=6; return o; }
            function f6() { const o = {}; o.a=1; o.b=2; o.c=3; o.d=4; o.e=5; o.f=6; o.g=7; return o; }
            function f4(i) {
                const o = {};
                for (let k = 0; k < 20; k++) o['k' + i + '_' + k] = k;
                return o;
            }
            function f5() {
                const o = {};
                o.p0=0; o.p1=1; o.p2=2; o.p3=3; o.p4=4;
                o.p5=5; o.p6=6; o.p7=7; o.p8=8; o.p9=9;
                return o;
            }
            for (let i = 0; i < 12; i++) {
                globalThis.r0 = f0(); globalThis.r1 = f1(); globalThis.r2 = f2();
                globalThis.r3 = f3(); globalThis.r4 = f4(i); globalThis.r5 = f5();
                globalThis.r6 = f6();
            }
        ";
        engine.eval_script(script).expect("script");
        let r0 = object(&mut engine, "r0");
        let r1 = object(&mut engine, "r1");
        let r2 = object(&mut engine, "r2");
        let r3 = object(&mut engine, "r3");
        let r4 = object(&mut engine, "r4");
        let r5 = object(&mut engine, "r5");
        let r6 = object(&mut engine, "r6");
        let vm = &engine.realm().vm;
        assert_eq!(vm.heap.inline_cap(r0), 0);
        assert_eq!(vm.heap.inline_cap(r1), 2);
        assert_eq!(vm.heap.inline_cap(r2), 4);
        assert_eq!(vm.heap.inline_cap(r3), 6);
        assert_eq!(vm.heap.shape_of(r4), ShapeId::DICT);
        assert_eq!(vm.heap.inline_cap(r4), 0);
        assert_eq!(vm.heap.inline_cap(r5), 4);
        assert_eq!(vm.heap.inline_cap(r6), 8);
        let f0 = object(&mut engine, "f0");
        let vm = &engine.realm().vm;
        let chunk = crate::builtins::function::closure_chunk_of(vm, f0).expect("chunk");
        let body = vm
            .chunks
            .get(chunk)
            .expect("entry")
            .as_resident()
            .expect("resident");
        let word = body
            .code
            .iter()
            .copied()
            .find(|&word| decode_op(word) == Opcode::NewObject)
            .expect("NewObject");
        assert_eq!(decode_bx(word) & NEW_OBJECT_LEARN, 0);
        assert_eq!(decode_bx(word) >> 13, 0);
        assert!(engine.realm().vm.heap.literal_sites.is_none());
    }

    #[test]
    fn large_literal_presizes_outside_buffer_once() {
        let mut engine = Engine::new().expect("engine");
        let props = (0..30)
            .map(|i| format!("p{i}:{i}"))
            .collect::<Vec<_>>()
            .join(",");
        engine
            .eval_script(&format!("globalThis.big = {{{props}}};"))
            .expect("script");
        let id = object(&mut engine, "big");
        let heap = &engine.realm().vm.heap;
        assert_eq!(heap.inline_cap(id), 8);
        assert_eq!(heap.outside_room(id), 24);
    }

    #[test]
    fn small_literal_grows_upward_and_never_shrinks_below_class1() {
        let mut engine = Engine::new().expect("engine");
        let script = "
            function grow() { const o = { a: 1, b: 2 }; o.c = 3; return o; }
            function keep() { const o = { a: 1 }; delete o.a; return o; }
            for (let i = 0; i < 12; i++) {
                globalThis.grown = grow();
                globalThis.kept = keep();
            }
        ";
        engine.eval_script(script).expect("script");
        let grown = object(&mut engine, "grown");
        let kept = object(&mut engine, "kept");
        let heap = &engine.realm().vm.heap;
        assert_eq!(heap.inline_cap(grown), 4);
        assert_eq!(heap.outside_room(grown), 0);
        assert_eq!(heap.inline_cap(kept), 2);
    }

    #[test]
    fn recursive_literal_construction_preserves_needed_class() {
        let mut engine = Engine::new().expect("engine");
        let script = "
            function tree(d) {
                if (d === 0) return { a: 1, b: 2 };
                return { left: tree(d - 1), right: tree(d - 1) };
            }
            function rec(d) {
                const o = {};
                if (d > 0) o.child = rec(d - 1);
                o.a = 1; o.b = 2; o.c = 3;
                return o;
            }
            for (let i = 0; i < 12; i++) {
                globalThis.t = tree(4);
                globalThis.r = rec(4);
            }
        ";
        engine.eval_script(script).expect("script");
        let t = object(&mut engine, "t");
        let r = object(&mut engine, "r");
        let heap = &engine.realm().vm.heap;
        assert_eq!(heap.inline_cap(t), 2);
        assert_eq!(heap.inline_cap(r), 4);
    }

    #[test]
    fn shallow_first_call_does_not_block_deeper_non_recursive_calls() {
        let mut engine = Engine::new().expect("engine");
        let script = "
            function make() { return {}; }
            globalThis.first = make();
            function deep(n) { return n > 0 ? deep(n - 1) : make(); }
            for (let i = 0; i < 12; i++) globalThis.last = deep(5);
        ";
        engine.eval_script(script).expect("script");
        let first = object(&mut engine, "first");
        let last = object(&mut engine, "last");
        let heap = &engine.realm().vm.heap;
        assert_eq!(heap.inline_cap(first), 4);
        assert_eq!(heap.inline_cap(last), 0);
    }

    #[test]
    fn gc_harvest_dead_chunks_swap_and_capacity_eviction() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_value("function f() { return {}; }")
            .expect("define");
        for _ in 0..12 {
            engine.eval_value("globalThis.last = f()").expect("call");
            engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        }
        let last = object(&mut engine, "last");
        assert_eq!(engine.realm().vm.heap.inline_cap(last), 0);
        assert!(engine.realm().vm.heap.literal_sites.is_none());
        for _ in 0..3 {
            engine
                .eval_value("eval('(() => ({}))()')")
                .expect("eval literal");
        }
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert!(engine.realm().vm.heap.literal_sites.is_none());
        let f = object(&mut engine, "f");
        let vm = &engine.realm().vm;
        let chunk = crate::builtins::function::closure_chunk_of(vm, f).expect("chunk");
        let body = vm
            .chunks
            .get(chunk)
            .expect("entry")
            .as_resident()
            .expect("resident");
        let bytes = crate::compiler::serialize_chunk(body);
        let restored = crate::compiler::deserialize_chunk(&bytes).expect("restore");
        let word = restored
            .code
            .iter()
            .copied()
            .find(|&word| decode_op(word) == Opcode::NewObject)
            .expect("NewObject");
        assert_eq!(decode_bx(word), 0);
        let mut sites = LiteralSites::default();
        let id = ObjectId::from_raw(1).expect("id");
        for index in 0..MAX_SITES {
            sites.record_last((ChunkId::from_index(index), 0), id, 1, 0);
        }
        let new_key = (ChunkId::from_index(99_999), 0);
        sites.record_last(new_key, id, 1, 0);
        assert!(sites.sites.contains_key(&new_key));
        assert_eq!(sites.sites.len(), 1);
    }
}
