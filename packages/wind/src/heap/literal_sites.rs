// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-site slab-class learning for `Opcode::NewObject` literals with constant bytecode.
//! Settled classes live in a bounded 2-way table on `Heap` instead of patching code.

use rustc_hash::FxHashMap;

use super::{Heap, SLAB_CLASSES, SlabClass};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::CallFrame;

const SAMPLES: u8 = 8;
const MAX_SITES: usize = 512;
const SETTLED_SLOTS: usize = 1024;

/// One entry in the 2-way settled literal cache: instruction address plus learned class.
/// Zero `pc` marks an empty slot because live bytecode addresses are always non-null.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SettledSlot {
    pc: usize,
    class: SlabClass,
}

impl SettledSlot {
    const EMPTY: Self = Self {
        pc: 0,
        class: SlabClass::Class0,
    };
}

/// Fixed 1024-slot (512 2-way sets) cache of settled literal classes keyed by code address.
/// Lazily allocated at 8 KiB on wasm32 on first settle and invalidated by `chunks.evictions()`.
pub(crate) type SettledTable = [SettledSlot; SETTLED_SLOTS];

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
/// Reports whether the site keeps sampling or settles on a slab class.
#[derive(Clone, Copy)]
pub(crate) enum SiteOutcome {
    Learn,
    Nested,
    Settled(SlabClass),
}

#[inline(always)]
fn slot_index(pc_addr: usize) -> usize {
    (((pc_addr >> 2) as u32).wrapping_mul(0x9E37_79B1) >> 22) as usize
}

#[cold]
#[inline(never)]
fn alloc_settled() -> Box<SettledTable> {
    vec![SettledSlot::EMPTY; SETTLED_SLOTS]
        .into_boxed_slice()
        .try_into()
        .expect("settled literal table length")
}

/// Probes the 2-way settled cache by instruction address and chunk eviction epoch.
/// A stale hit can only choose another `SlabClass`: a question of speed, not of safety.
#[inline(always)]
pub(crate) fn settled_class(heap: &Heap, pc_addr: usize, code_epoch: u32) -> Option<SlabClass> {
    let settled = heap.literal_settled.as_deref()?;
    if heap.literal_settled_epoch != code_epoch {
        return None;
    }
    let slot = slot_index(pc_addr);
    let entry = settled[slot];
    if entry.pc == pc_addr {
        return Some(entry.class);
    }
    let alt = settled[slot ^ 1];
    if alt.pc == pc_addr {
        return Some(alt.class);
    }
    None
}

/// Records a settled slab class in the 2-way cache, keeping the primary slot sticky.
/// Clears stale entries whenever `code_epoch` advances after chunk eviction or sweep.
#[cold]
#[inline(never)]
pub(crate) fn record_settled(heap: &mut Heap, pc_addr: usize, code_epoch: u32, class: SlabClass) {
    let stale = heap.literal_settled.is_some() && heap.literal_settled_epoch != code_epoch;
    let settled = heap.literal_settled.get_or_insert_with(alloc_settled);
    if stale {
        settled.fill(SettledSlot::EMPTY);
    }
    heap.literal_settled_epoch = code_epoch;
    let slot = slot_index(pc_addr);
    let entry = SettledSlot { pc: pc_addr, class };
    if settled[slot].pc == 0 || settled[slot].pc == pc_addr {
        settled[slot] = entry;
    } else {
        settled[slot ^ 1] = entry;
    }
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
            // Drop cold one-shot entries so hot sites in large bundles can still settle
            // while keeping the active sampling map bounded.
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

    fn drop_dead_chunks(&mut self, is_live: &impl Fn(ChunkId) -> bool) {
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
    let min_class = match init_class {
        SlabClass::Class1 => SlabClass::Class1,
        SlabClass::Class3 => SlabClass::Class3,
        _ => SlabClass::Class0,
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
    // Objects above eight properties overflow Class4 anyway, so capping at Class2 avoids
    // 32 B of unused inline slots per object.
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

/// Purges dead chunks from active sampling and drops the settled address cache on sweep.
/// `chunks.sweep` also bumps `evictions()`, so surviving sites re-populate cleanly.
pub(crate) fn drop_dead_literal_chunks(heap: &mut Heap, is_live: impl Fn(ChunkId) -> bool) {
    if let Some(table) = heap.literal_sites.as_mut() {
        table.drop_dead_chunks(&is_live);
        if table.is_empty() {
            heap.literal_sites = None;
        }
    }
    heap.literal_settled = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::{Opcode, decode_bx, decode_op};
    use crate::counters::{Event, total};
    use crate::{DefaultHost, Engine};

    fn object(engine: &mut Engine, name: &str) -> ObjectId {
        engine
            .eval_value(&format!("globalThis.{name}"))
            .expect("value")
            .as_object()
            .expect("object")
    }

    fn chunk_of(engine: &mut Engine, name: &str) -> ChunkId {
        let id = object(engine, name);
        let vm = &engine.realm().vm;
        crate::builtins::function::closure_chunk_of(vm, id).expect("chunk")
    }

    fn new_object_pc(engine: &Engine, chunk: ChunkId) -> (usize, u16) {
        let vm = &engine.realm().vm;
        let body = vm
            .chunks
            .get(chunk)
            .expect("entry")
            .as_resident()
            .expect("resident");
        let index = body
            .code
            .iter()
            .position(|&word| decode_op(word) == Opcode::NewObject)
            .expect("NewObject");
        (
            body.code.as_ptr().addr() + index * 4,
            decode_bx(body.code[index]),
        )
    }

    #[test]
    fn empty_literal_learns_all_classes_without_mutating_bytecode() {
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
        {
            let heap = &engine.realm().vm.heap;
            assert!(heap.literal_sites.is_none());
            assert!(heap.literal_settled.is_some());
        }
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
        let f0 = chunk_of(&mut engine, "f0");
        let (_, bx) = new_object_pc(&engine, f0);
        assert_ne!(bx & crate::compiler::bytecode::NEW_OBJECT_LEARN, 0);
        assert_eq!(bx >> 13, 2);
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
    fn medium_literals_learn_post_literal_growth_without_shrinking_class3() {
        let mut engine = Engine::new().expect("engine");
        let script = "
            function grow4() { const o = { a: 1, b: 2, c: 3, d: 4 }; o.e = 5; return o; }
            function keep4() { return { a: 1, b: 2, c: 3, d: 4 }; }
            function grow5() { const o = { a: 1, b: 2, c: 3, d: 4, e: 5 }; o.f = 6; o.g = 7; return o; }
            function shrink5() { const o = { a: 1, b: 2, c: 3, d: 4, e: 5 }; delete o.a; delete o.b; delete o.c; return o; }
            for (let i = 0; i < 12; i++) {
                globalThis.r_grow4 = grow4();
                globalThis.r_keep4 = keep4();
                globalThis.r_grow5 = grow5();
                globalThis.r_shrink5 = shrink5();
            }
        ";
        engine.eval_script(script).expect("script");
        let grow4 = object(&mut engine, "r_grow4");
        let keep4 = object(&mut engine, "r_keep4");
        let grow5 = object(&mut engine, "r_grow5");
        let shrink5 = object(&mut engine, "r_shrink5");
        let heap = &engine.realm().vm.heap;
        assert_eq!(heap.inline_cap(grow4), 6);
        assert_eq!(heap.outside_room(grow4), 0);
        assert_eq!(heap.inline_cap(keep4), 4);
        assert_eq!(heap.outside_room(keep4), 0);
        assert_eq!(heap.inline_cap(grow5), 8);
        assert_eq!(heap.outside_room(grow5), 0);
        assert_eq!(heap.inline_cap(shrink5), 6);
        let grow4_fn = {
            let vm = &mut engine.realm_mut().vm;
            let atom = vm.atoms.intern("grow4");
            vm.global_binding(atom).expect("grow4").value
        };
        {
            let vm = &mut engine.realm_mut().vm;
            vm.collect_garbage(&mut DefaultHost);
            for _ in 0..12 {
                vm.call_value(grow4_fn, Value::UNDEFINED, &[], &mut DefaultHost)
                    .expect("rewarm");
            }
        }
        let before = total(Event::Buffer);
        {
            let vm = &mut engine.realm_mut().vm;
            for _ in 0..20 {
                vm.call_value(grow4_fn, Value::UNDEFINED, &[], &mut DefaultHost)
                    .expect("steady");
            }
        }
        assert_eq!(total(Event::Buffer) - before, 0);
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
    fn gc_harvest_dead_chunks_eviction_clone_and_capacity_eviction() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("function f() { return {}; } function step() { globalThis.last = f(); }")
            .expect("define");
        let step = {
            let vm = &mut engine.realm_mut().vm;
            let atom = vm.atoms.intern("step");
            vm.global_binding(atom).expect("step").value
        };
        for _ in 0..12 {
            let vm = &mut engine.realm_mut().vm;
            vm.call_value(step, crate::value::Value::UNDEFINED, &[], &mut DefaultHost)
                .expect("call");
            vm.collect_garbage(&mut DefaultHost);
        }
        let last = object(&mut engine, "last");
        assert_eq!(engine.realm().vm.heap.inline_cap(last), 0);
        assert!(engine.realm().vm.heap.literal_sites.is_none());
        assert!(engine.realm().vm.heap.literal_settled.is_some());
        for _ in 0..3 {
            engine
                .eval_value("eval('(() => ({}))()')")
                .expect("eval literal");
        }
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert!(engine.realm().vm.heap.literal_sites.is_none());
        assert!(engine.realm().vm.heap.literal_settled.is_none());
        let f = chunk_of(&mut engine, "f");
        for _ in 0..12 {
            let vm = &mut engine.realm_mut().vm;
            vm.call_value(step, crate::value::Value::UNDEFINED, &[], &mut DefaultHost)
                .expect("call");
        }
        let (pc, _) = new_object_pc(&engine, f);
        let vm = &mut engine.realm_mut().vm;
        let epoch = vm.chunks.evictions();
        assert!(settled_class(&vm.heap, pc, epoch).is_some());
        vm.chunks.note_eviction();
        let next_epoch = vm.chunks.evictions();
        assert_eq!(settled_class(&vm.heap, pc, next_epoch), None);
        for _ in 0..12 {
            vm.call_value(step, crate::value::Value::UNDEFINED, &[], &mut DefaultHost)
                .expect("call");
        }
        let vm = &mut engine.realm_mut().vm;
        assert_eq!(vm.heap.literal_settled_epoch, vm.chunks.evictions());
        let last = {
            let atom = vm.atoms.intern("last");
            vm.global_binding(atom)
                .expect("last")
                .value
                .as_object()
                .expect("object")
        };
        assert_eq!(vm.heap.inline_cap(last), 0);
        let body = vm
            .chunks
            .get(f)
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
        assert_ne!(
            decode_bx(word) & crate::compiler::bytecode::NEW_OBJECT_LEARN,
            0
        );
        assert_eq!(decode_bx(word) >> 13, 2);
        let cloned = vm.heap.clone();
        assert!(cloned.literal_sites.is_none());
        assert!(cloned.literal_settled.is_none());
        assert_eq!(cloned.literal_settled_epoch, 0);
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

    #[test]
    fn settled_table_two_way_collision_and_epoch_reset() {
        let mut heap = Heap::new();
        let pc1 = 0x1000usize;
        let target = slot_index(pc1);
        let mut pc = 0x1004usize;
        let mut pc2 = None;
        while pc < 0x100000 {
            if slot_index(pc) == target {
                pc2 = Some(pc);
                break;
            }
            pc += 4;
        }
        let pc2 = pc2.expect("second colliding address");
        let mut pc = pc2 + 4;
        let mut pc3 = None;
        while pc < 0x200000 {
            if slot_index(pc) == target {
                pc3 = Some(pc);
                break;
            }
            pc += 4;
        }
        let pc3 = pc3.expect("third colliding address");
        record_settled(&mut heap, pc1, 1, SlabClass::Class0);
        record_settled(&mut heap, pc2, 1, SlabClass::Class3);
        assert_eq!(settled_class(&heap, pc1, 1), Some(SlabClass::Class0));
        assert_eq!(settled_class(&heap, pc2, 1), Some(SlabClass::Class3));
        record_settled(&mut heap, pc3, 1, SlabClass::Class4);
        assert_eq!(settled_class(&heap, pc1, 1), Some(SlabClass::Class0));
        assert_eq!(settled_class(&heap, pc3, 1), Some(SlabClass::Class4));
        assert_eq!(settled_class(&heap, pc2, 1), None);
        assert_eq!(settled_class(&heap, pc1, 2), None);
        assert_eq!(settled_class(&heap, pc2, 2), None);
        assert_eq!(settled_class(&heap, pc3, 2), None);
        record_settled(&mut heap, pc2, 2, SlabClass::Class1);
        assert_eq!(settled_class(&heap, pc2, 2), Some(SlabClass::Class1));
        assert_eq!(settled_class(&heap, pc1, 2), None);
        assert_eq!(settled_class(&heap, pc3, 2), None);
    }
}
