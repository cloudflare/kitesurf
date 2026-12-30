// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! How much room a new instance gets. Its first properties fit in the object itself, and later
//! ones need a second allocation, so the right size saves memory without costing speed.

use crate::heap::{ObjHeader, ObjectKind, SlabClass, literal_sites};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::frame::FRAME_IS_SAMPLED;

/// Instances get the largest size until this many of them have shown what they need. The
/// prototype keeps the record, because every instance leads to it, whoever constructs it.
const SAMPLES: u32 = 8;
const SAMPLE: u32 = 1 << 8;
const NEED_SHIFT: u32 = 16;
/// Tells a record apart from the tags that boxed values and other special objects keep in the
/// same header word. Those are never replaced.
const RECORD: u32 = 0xA5 << 24;

/// The record of a prototype, or `None` for one that cannot have any. Object.prototype stays
/// out, as its instances have nothing in common.
fn record(vm: &Vm, proto: ObjectId) -> Option<(ObjHeader, u32)> {
    let header = vm.heap.header(proto);
    let word = header.aux_u32;
    let usable = word == 0 || word & (0xFF << 24) == RECORD;
    let plain = header.kind == ObjectKind::Ordinary && Some(proto) != vm.intrinsics.object_proto;
    (plain && usable).then_some((header, word))
}

fn samples(word: u32) -> u32 {
    (word >> 8) & 0xFF
}

fn keep_need(vm: &mut Vm, proto: ObjectId, mut header: ObjHeader, count: u32) {
    let need = (header.aux_u32 >> NEED_SHIFT) & 0xFF;
    let need = need.max(count.min(0xFF));
    header.aux_u32 = (header.aux_u32 & !(0xFF << NEED_SHIFT)) | (need << NEED_SHIFT) | RECORD;
    vm.heap.set_header(proto, &header);
}

/// Reads the sample record word of an ordinary non-`Object.prototype` prototype from one
/// granule word instead of copying the full 32-byte header on every construction.
#[inline(always)]
fn record_word(vm: &Vm, proto: ObjectId) -> Option<u32> {
    if Some(proto) == vm.intrinsics.object_proto {
        return None;
    }
    let word3 = vm.heap.cells.get(proto.raw() as usize + 1)?[1];
    let kind = ((word3 >> 16) & 0xFF) as u8;
    let word = (word3 >> 32) as u32;
    let usable = word == 0 || word & (0xFF << 24) == RECORD;
    (kind == ObjectKind::Ordinary as u8 && usable).then_some(word)
}

/// The size of a new instance, and the frame flag for a constructor whose instance still counts
/// as a sample. Prototypes without a record never need any.
#[inline(always)]
fn class_for(vm: &Vm, proto: Option<ObjectId>) -> (SlabClass, u16) {
    match proto.and_then(|proto| record_word(vm, proto)) {
        Some(word) if samples(word) >= SAMPLES => {
            let need = (word >> NEED_SHIFT) & 0xFF;
            (SlabClass::for_prop_count(need.max(1) as u16), 0)
        }
        Some(_) => (SlabClass::Class4, FRAME_IS_SAMPLED),
        None => (SlabClass::Class4, 0),
    }
}

/// Returns `FRAME_IS_SAMPLED` only while a derived class prototype still needs samples.
/// Once settled, derived constructors skip `instance::learn` on every return.
#[inline(always)]
pub(crate) fn sampled_flag(vm: &Vm, proto: ObjectId) -> u16 {
    match record_word(vm, proto) {
        Some(word) if samples(word) < SAMPLES => FRAME_IS_SAMPLED,
        _ => 0,
    }
}

/// The size of an object made by `Object.create(proto, props)`. A null prototype without
/// properties starts empty, and a recorded prototype shares its learned need with `new`.
pub(crate) fn class_for_create(
    vm: &Vm,
    proto: Option<ObjectId>,
    passed_props: Option<u16>,
) -> SlabClass {
    let Some(proto) = proto else {
        return SlabClass::for_prop_count(passed_props.unwrap_or(0));
    };
    match record(vm, proto) {
        Some((_, word)) => {
            let need = ((word >> NEED_SHIFT) & 0xFF) as u16;
            let count = passed_props.map_or(need.max(1), |props| props.max(need));
            SlabClass::for_prop_count(count)
        }
        None => passed_props.map_or(SlabClass::Class4, SlabClass::for_prop_count),
    }
}

/// Allocates what `new` hands to a constructor, together with the flag for its frame. The
/// prototype must be reachable from something else.
#[inline]
pub(crate) fn create(vm: &mut Vm, proto: Option<ObjectId>) -> (Value, u16) {
    let (class, sampled) = class_for(vm, proto);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::EMPTY;
    header.proto = proto;
    let id = vm.rooted_alloc_object(class, header);
    (Value::from_object(id), sampled)
}

/// Always-inlined instance allocation for hot constructor paths so `new` and `super()`
/// avoid an out-of-line `alloc_object` call and 32-byte shadow-stack `ObjHeader` frame.
#[inline(always)]
pub(crate) fn create_inline(vm: &mut Vm, proto: Option<ObjectId>) -> (Value, u16) {
    let (value, sampled, _) = create_inline_with_class(vm, proto);
    (value, sampled)
}

/// Always-inlined instance allocation that also returns the slab class for the constructor
/// cache, using the inline free-list pop when the collector is not tracing every allocation.
#[inline(always)]
pub(super) fn create_inline_with_class(
    vm: &mut Vm,
    proto: Option<ObjectId>,
) -> (Value, u16, SlabClass) {
    let (class, sampled) = class_for(vm, proto);
    #[cfg(not(feature = "gc_zeal"))]
    let id = vm.heap.alloc_ordinary_empty_fast(class, proto);
    #[cfg(feature = "gc_zeal")]
    let id = vm.alloc_ordinary_empty(class, proto);
    (Value::from_object(id), sampled, class)
}

/// Called when a constructor with `FRAME_IS_SAMPLED` returns, with the object it has
/// initialized.
pub(crate) fn learn(vm: &mut Vm, instance: Value) {
    let proto = instance.as_object().and_then(|id| vm.heap.proto_of(id));
    if let Some(proto) = proto
        && let Some((header, word)) = record(vm, proto)
        && samples(word) < SAMPLES
    {
        sample(vm, proto, header, instance);
    }
}

#[cold]
fn sample(vm: &mut Vm, proto: ObjectId, mut header: ObjHeader, instance: Value) {
    let Some(id) = instance.as_object() else {
        return;
    };
    let count = match vm.heap.shape_of(id) {
        ShapeId::EMPTY => 0,
        shape => match vm.heap.shapes.shape(shape) {
            Some(data) if shape.is_dynamic() => u32::from(data.prop_count()),
            _ => u32::from(SlabClass::Class4.inline_slots()),
        },
    };
    header.aux_u32 += SAMPLE;
    keep_need(vm, proto, header, count);
}

/// Called when an object needs more room outside its cell. Keeps post-overflow growth apart from
/// the prototype's initial need so one large outlier does not bloat smaller siblings.
pub(crate) fn outgrown(vm: &mut Vm, id: ObjectId, count: u16) -> (u16, bool) {
    let instance = vm.heap.header(id);
    let Some(proto) = instance
        .proto
        .filter(|_| instance.kind == ObjectKind::Ordinary)
    else {
        return (count, false);
    };
    let Some((mut header, word)) = record(vm, proto) else {
        return (count, false);
    };
    let settled = samples(word) >= SAMPLES;
    let need = ((word >> NEED_SHIFT) & 0xFF) as u16;
    let late = (word & 0xFF) as u16;
    let first = vm.heap.outside_room(id) == 0;
    let known = if first { count.max(need) } else { count };
    if first {
        let next_need = need.max(count.min(0xFF));
        let next_word =
            (word & !(0xFF << NEED_SHIFT)) | (u32::from(next_need) << NEED_SHIFT) | RECORD;
        if next_word != word {
            header.aux_u32 = next_word;
            vm.heap.set_header(proto, &header);
            // Unsettled prototypes never cache a slab class, and same-class growth keeps layouts
            // valid; drop only this prototype's entries when its settled class rises.
            if settled
                && SlabClass::for_prop_count(next_need.max(1))
                    != SlabClass::for_prop_count(need.max(1))
            {
                crate::vm::instance_of::clear_ctor_cache_for_proto(vm, proto);
            }
        }
    } else {
        let next_word = (word & !0xFF) | u32::from(late.max(count.min(0xFF))) | RECORD;
        if next_word != word {
            header.aux_u32 = next_word;
            vm.heap.set_header(proto, &header);
        }
    }
    // Shared prototypes can mix small and large object kinds, so an outlier's late count only
    // applies once a doubling buffer for this object would reach the same size class.
    let inline = u16::from(vm.heap.inline_cap(id));
    let limit = known.saturating_sub(inline).next_power_of_two().max(8);
    if late > known && late.saturating_sub(inline) <= limit {
        return (late, settled);
    }
    (known, first && settled && count <= need)
}

fn alloc_plain_id(vm: &mut Vm, class: SlabClass) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::EMPTY;
    header.proto = vm.intrinsics.object_proto;
    vm.rooted_alloc_object(class, header)
}

/// Allocates a 0–2 property literal directly in its learned slab class once settled.
/// Unsettled or evicted sites fall through to cold sampling without mutating bytecode.
#[inline(never)]
pub(crate) fn new_object_learn(vm: &mut Vm, bx: u16, pc_addr: usize) -> Value {
    if let Some(class) = literal_sites::settled_class(&vm.heap, pc_addr, vm.chunks.evictions()) {
        #[cfg(not(feature = "gc_zeal"))]
        let id = vm
            .heap
            .alloc_ordinary_empty_fast(class, vm.intrinsics.object_proto);
        #[cfg(feature = "gc_zeal")]
        let id = vm.alloc_ordinary_empty(class, vm.intrinsics.object_proto);
        return Value::from_object(id);
    }
    new_object_learn_slow(vm, bx, pc_addr)
}

#[cold]
#[inline(never)]
fn new_object_learn_slow(vm: &mut Vm, bx: u16, pc_addr: usize) -> Value {
    let init_class = SlabClass::from_u8((bx >> 13) as u8).unwrap_or(SlabClass::Class0);
    let Some(frame) = vm.frames.last().copied() else {
        return crate::vm::new_object(vm, (init_class as u16) << 13);
    };
    let chunk = frame.chunk();
    let ipc =
        (pc_addr.wrapping_sub(crate::vm::slot::active_code()) / core::mem::size_of::<u32>()) as u32;
    let depth = vm.frames.len().min(usize::from(u16::MAX)) as u16;
    let key = (chunk, ipc);
    let outcome = literal_sites::observe_site(&mut vm.heap, &vm.frames, key, init_class, depth);
    if let literal_sites::SiteOutcome::Nested = outcome {
        return crate::vm::new_object(vm, (init_class as u16) << 13);
    }
    if let literal_sites::SiteOutcome::Settled(best) = outcome {
        literal_sites::remove_site(&mut vm.heap, key);
        literal_sites::record_settled(&mut vm.heap, pc_addr, vm.chunks.evictions(), best);
        return crate::vm::new_object(vm, (best as u16) << 13);
    }
    let id = alloc_plain_id(vm, init_class);
    literal_sites::record_site_last(&mut vm.heap, key, id, depth, frame.reg_base());
    Value::from_object(id)
}

fn alloc_null_id(vm: &mut Vm, class: SlabClass) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::EMPTY;
    vm.rooted_alloc_object(class, header)
}

/// Allocates `Object.create(null)` in its per-site learned slab class once settled.
/// Starts at `Class0` so empty and dictionary-bound sites stay compact without extra slots.
#[inline(always)]
pub(crate) fn create_null_learn(vm: &mut Vm, site_bits: u64) -> Value {
    let code_base = crate::vm::slot::active_code();
    if code_base == 0 || !core::ptr::eq(&*vm, crate::vm::slot::addr()) {
        return Value::from_object(alloc_null_id(vm, SlabClass::Class0));
    }
    let resume_pc = (site_bits >> 32) as u32;
    let ipc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
    let pc_addr = code_base.wrapping_add((ipc as usize) * core::mem::size_of::<u32>());
    if let Some(class) = literal_sites::settled_class(&vm.heap, pc_addr, vm.chunks.evictions()) {
        #[cfg(not(feature = "gc_zeal"))]
        let id = vm.heap.alloc_ordinary_empty_fast(class, None);
        #[cfg(feature = "gc_zeal")]
        let id = vm.alloc_ordinary_empty(class, None);
        return Value::from_object(id);
    }
    create_null_learn_slow(vm, ipc, pc_addr)
}

#[cold]
#[inline(never)]
fn create_null_learn_slow(vm: &mut Vm, ipc: u32, pc_addr: usize) -> Value {
    let Some(frame) = vm.frames.last().copied() else {
        return Value::from_object(alloc_null_id(vm, SlabClass::Class0));
    };
    let chunk = frame.chunk();
    if let Some(class) = literal_sites::find_null_settled(&vm.heap, chunk, ipc) {
        literal_sites::record_settled(&mut vm.heap, pc_addr, vm.chunks.evictions(), class);
        return Value::from_object(alloc_null_id(vm, class));
    }
    let depth = vm.frames.len().min(usize::from(u16::MAX)) as u16;
    let key = (chunk, ipc);
    let outcome =
        literal_sites::observe_site(&mut vm.heap, &vm.frames, key, SlabClass::Class0, depth);
    if let literal_sites::SiteOutcome::Nested = outcome {
        return Value::from_object(alloc_null_id(vm, SlabClass::Class0));
    }
    if let literal_sites::SiteOutcome::Settled(best) = outcome {
        literal_sites::remove_site(&mut vm.heap, key);
        literal_sites::record_settled(&mut vm.heap, pc_addr, vm.chunks.evictions(), best);
        literal_sites::record_null_settled(&mut vm.heap, chunk, ipc, best);
        return Value::from_object(alloc_null_id(vm, best));
    }
    let id = alloc_null_id(vm, SlabClass::Class0);
    literal_sites::record_site_last(&mut vm.heap, key, id, depth, frame.reg_base());
    Value::from_object(id)
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::{String, ToString};

    use crate::Engine;
    use crate::counters::{Event, total};

    fn room(engine: &mut Engine, source: &str) -> u8 {
        let source = format!("globalThis.probe = {source}; 0");
        engine.eval_script(&source).expect(&source);
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.atoms.intern("probe");
        let object = vm.global_binding(atom).expect("probe").value;
        vm.heap
            .header(object.as_object().expect("object"))
            .inline_cap
    }

    #[test]
    fn instances_get_the_room_that_earlier_ones_needed() {
        for (constructor, extra, expected) in [
            ("function () {}", "", 2),
            ("function () { this.a = 1; this.b = 2 }", "", 2),
            ("function () { this.a = this.b = this.c = 1 }", "", 4),
            (
                "class { constructor() { this.x = this.y = this.z = 1 } }",
                "",
                4,
            ),
            (
                "class extends P { constructor() { super(); this.c = 1 } }",
                "",
                4,
            ),
            (
                "class extends P { constructor() { super(); this.c = this.d = this.e = 1 } }",
                "",
                6,
            ),
            (
                "class extends P { constructor() { super(); this.c = this.d = this.e = \
                 this.f = this.g = 1 } }",
                "",
                8,
            ),
            (
                "function () { for (let i = 0; i < 20; i++) this['p' + i] = i }",
                "",
                8,
            ),
            ("function () { this.a = 1 }", "o.b = o.c = o.d = 1", 4),
            (
                "Object.assign(function () { this.a = 1 }, { prototype: { x: 1 } })",
                "o.b = o.c = o.d = 1",
                4,
            ),
        ] {
            let mut engine = Engine::new().expect("engine");
            let setup = format!(
                "var P = function () {{ this.a = this.b = 1 }}; var F = {constructor};
                 var make = () => {{ const o = new F; {extra}; return o }}; 0"
            );
            engine.eval_script(&setup).expect("setup");
            assert_eq!(room(&mut engine, "make()"), 8, "{constructor}");
            engine
                .eval_script("for (let i = 0; i < 20; i++) make(); 0")
                .expect("warm up");
            assert_eq!(room(&mut engine, "make()"), expected, "{constructor}");
        }
    }

    #[test]
    fn a_large_instance_allocates_the_rest_of_its_properties_once() {
        let mut engine = Engine::new().expect("engine");
        let writes: String = (0..20).map(|i| format!("this.p{i} = {i};")).collect();
        let setup = format!("var Big = function () {{ {writes} }}; new Big; new Big; 0");
        engine.eval_script(&setup).expect("setup");
        let before = total(Event::Buffer);
        assert_eq!(room(&mut engine, "new Big"), 8);
        assert_eq!(total(Event::Buffer) - before, 1);
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.atoms.intern("probe");
        let object = vm.global_binding(atom).expect("probe").value;
        let object = object.as_object().expect("object");
        assert_eq!(vm.heap.outside_room(object), 16);
    }

    fn probe_outside_room(engine: &mut Engine) -> usize {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.atoms.intern("probe");
        let object = vm.global_binding(atom).expect("probe").value;
        vm.heap.outside_room(object.as_object().expect("object"))
    }

    #[test]
    fn warmed_instances_get_exact_outside_room_and_learn_post_ctor_growth() {
        let mut grid = Engine::new().expect("engine");
        grid.eval_script(
            "function GridNode(x, y, w) { this.x = x; this.y = y; this.w = w; }
             function init(n) { n.f = 0; n.g = 0; n.h = 0; n.v = false; n.c = false; n.p = null; }
             var nodes = [];
             for (var i = 0; i < 12; i++) nodes.push(new GridNode(i, i, 1));
             for (var i = 0; i < 12; i++) init(nodes[i]);
             globalThis.probe = nodes[11];
             nodes[11].x === 11 && nodes[11].p === null",
        )
        .expect("grid");
        assert_eq!(room(&mut grid, "nodes[11]"), 4);
        assert_eq!(probe_outside_room(&mut grid), 6);

        let mut big = Engine::new().expect("engine");
        let writes: String = (0..20).map(|i| format!("this.p{i} = {i};")).collect();
        let setup = format!(
            "var Big = function () {{ {writes} }};
             for (var i = 0; i < 10; i++) new Big; 0"
        );
        big.eval_script(&setup).expect("big setup");
        let before = total(Event::Buffer);
        assert_eq!(room(&mut big, "new Big"), 8);
        assert_eq!(total(Event::Buffer) - before, 1);
        assert_eq!(probe_outside_room(&mut big), 12);

        let mut wide = Engine::new().expect("engine");
        let ctor_writes: String = (0..17).map(|i| format!("this.p{i} = {i};")).collect();
        let setup = format!(
            "var Wide = function () {{ {ctor_writes} }};
             var make = () => {{ var o = new Wide; o.p17 = 17; o.p18 = 18; return o; }};
             for (var i = 0; i < 12; i++) make(); 0"
        );
        wide.eval_script(&setup).expect("wide setup");
        let before = total(Event::Buffer);
        assert_eq!(room(&mut wide, "make()"), 8);
        assert_eq!(total(Event::Buffer) - before, 1);
        assert_eq!(probe_outside_room(&mut wide), 12);
    }

    #[test]
    fn outlier_post_ctor_growth_does_not_bloat_small_siblings() {
        let mut engine = Engine::new().expect("engine");
        let ctor: String = (0..8).map(|i| format!("this.p{i} = {i};")).collect();
        let extra: String = (8..50).map(|i| format!("big.p{i} = {i};")).collect();
        let setup = format!(
            "function Node() {{ {ctor} }}
             for (var i = 0; i < 10; i++) {{ var n = new Node(); n.p8 = 8; }}
             var big = new Node();
             {extra}
             var small = new Node();
             small.p8 = 8;
             globalThis.probe = small;
             big.p49 === 49 && small.p8 === 8"
        );
        assert_eq!(engine.eval_script(&setup).expect("setup"), "true");
        assert_eq!(room(&mut engine, "small"), 8);
        assert_eq!(probe_outside_room(&mut engine), 2);
    }

    #[test]
    fn small_objects_can_still_grow() {
        let source = "(() => {
            class P { constructor(x) { this.x = x } }
            const read = (o) => o.x + (o.y ?? 0) + (o.z ?? 0) + (o.w ?? 0);
            let sum = 0;
            for (let i = 0; i < 60; i++) {
                const p = new P(i);
                if (i % 3) p.y = 1;
                if (i % 5 === 0) for (const k of ['z', 'w', 'v', 'u', 't', 's', 'r', 'q']) p[k] = 2;
                sum += read(p);
                if (Object.keys(p).length !== 1 + (i % 3 ? 1 : 0) + (i % 5 ? 0 : 8)) return 'keys ' + i;
            }
            class D extends P {}
            const d = Array.from({ length: 12 }, (_, i) => new D(i));
            return sum + ',' + d.map((o) => o.x).join('');
        })()";
        assert_eq!(
            crate::eval_fresh(source).expect("result"),
            "1858,01234567891011"
        );
    }

    /// The heap moves while it grows, and a constructor must not look for the variables it
    /// captured in the old place.
    #[test]
    fn constructors_find_captured_variables_while_the_heap_grows() {
        // The gc_zeal build collects before every allocation, so many objects take minutes there.
        let count = if cfg!(feature = "gc_zeal") {
            300
        } else {
            100_000
        };
        let source = "(() => {
            const make = (k) => function C() { this.a = k };
            const C = make(7), keep = [];
            for (let i = 0; i < COUNT; i++) keep.push(new C());
            return keep.every((object) => object.a === 7);
        })()"
            .replace("COUNT", &count.to_string());
        assert_eq!(crate::eval_fresh(&source).expect("run"), "true");
    }

    #[test]
    fn object_create_sizes_null_and_prototype_cells() {
        let mut engine = Engine::new().expect("engine");
        assert_eq!(room(&mut engine, "Object.create(null)"), 0);
        let map_result = engine
            .eval_script(
                "(() => {
                    const m = Object.create(null);
                    for (let i = 0; i < 25; i++) m['k' + i] = i;
                    return m.k0 + ',' + m.k15 + ',' + m.k24 + ',' + Object.getPrototypeOf(m);
                })()",
            )
            .expect("null map");
        assert_eq!(map_result, "0,15,24,null");

        engine
            .eval_script("var proto = { tag: 1 }; 0")
            .expect("proto");
        assert_eq!(room(&mut engine, "Object.create(proto)"), 2);
        engine
            .eval_script("var w = Object.create(proto); w.a = 1; w.b = 2; w.c = 3; 0")
            .expect("grow to 3");
        assert_eq!(room(&mut engine, "Object.create(proto)"), 4);
        engine
            .eval_script("var w2 = Object.create(proto); w2.a = w2.b = w2.c = w2.d = w2.e = 1; 0")
            .expect("grow to 5");
        assert_eq!(room(&mut engine, "Object.create(proto)"), 6);
        engine
            .eval_script(
                "var w3 = Object.create(proto);
                 w3.a = w3.b = w3.c = w3.d = w3.e = w3.f = w3.g = 1; 0",
            )
            .expect("grow to 7");
        assert_eq!(room(&mut engine, "Object.create(proto)"), 8);

        engine
            .eval_script(
                "function Four() { this.a = 1; this.b = 2; this.c = 3; this.d = 4; }
                 function Six() {
                     this.a = 1; this.b = 2; this.c = 3;
                     this.d = 4; this.e = 5; this.f = 6;
                 }
                 function Seven() {
                     this.a = 1; this.b = 2; this.c = 3; this.d = 4;
                     this.e = 5; this.f = 6; this.g = 7;
                 }
                 for (var i = 0; i < 10; i++) {
                     new Four(); new Six(); new Seven();
                 } 0",
            )
            .expect("warm ctors");
        assert_eq!(room(&mut engine, "Object.create(Four.prototype)"), 4);
        assert_eq!(room(&mut engine, "Object.create(Six.prototype)"), 6);
        assert_eq!(room(&mut engine, "Object.create(Seven.prototype)"), 8);

        assert_eq!(room(&mut engine, "Object.create(Object.prototype)"), 8);
        assert_eq!(room(&mut engine, "Object.create(Array.prototype)"), 8);
        engine
            .eval_script("var boxed = new Number(7); 0")
            .expect("boxed");
        assert_eq!(room(&mut engine, "Object.create(boxed)"), 8);
        let boxed_val = engine
            .eval_script(
                "var bc = Object.create(boxed);
                 for (var i = 0; i < 10; i++) bc['p' + i] = i;
                 boxed.valueOf()",
            )
            .expect("boxed intact");
        assert_eq!(boxed_val, "7");
    }

    #[test]
    fn object_create_sizes_from_property_descriptors() {
        let mut engine = Engine::new().expect("engine");
        assert_eq!(room(&mut engine, "Object.create(null, {})"), 0);
        assert_eq!(room(&mut engine, "Object.create(null, 42)"), 0);
        assert_eq!(
            room(
                &mut engine,
                "Object.create(null, { a: { value: 1 }, b: { value: 2 } })",
            ),
            2,
        );
        assert_eq!(
            room(
                &mut engine,
                "Object.create(null, { a: { value: 1 }, b: { value: 2 }, c: { value: 3 } })",
            ),
            4,
        );
        assert_eq!(
            room(
                &mut engine,
                "Object.create(null, {
                    a: { value: 1 }, b: { value: 2 }, c: { value: 3 },
                    d: { value: 4 }, e: { value: 5 },
                })",
            ),
            6,
        );
        assert_eq!(
            room(
                &mut engine,
                "Object.create(null, {
                    a: { value: 1 }, b: { value: 2 }, c: { value: 3 },
                    d: { value: 4 }, e: { value: 5 }, f: { value: 6 }, g: { value: 7 },
                })",
            ),
            8,
        );
        // A getter-only accessor stays in the shape, so both named properties have room.
        assert_eq!(
            room(
                &mut engine,
                "Object.create(null, { a: { get() { return 1; } }, b: { value: 2 } })",
            ),
            2,
        );
        assert_eq!(
            engine
                .eval_script("probe.a + ',' + probe.b")
                .expect("accessor"),
            "1,2",
        );
        assert_eq!(
            room(
                &mut engine,
                "Object.create(null, { 0: { value: 9 }, a: { value: 1 } })",
            ),
            0,
        );
        assert_eq!(
            engine
                .eval_script("probe[0] + ',' + probe.a")
                .expect("index dict"),
            "9,1",
        );
        assert_eq!(
            room(
                &mut engine,
                "Object.create(null, {
                    0: { value: 9, writable: true, enumerable: true, configurable: true },
                })",
            ),
            0,
        );
        assert_eq!(engine.eval_script("probe[0]").expect("plain index"), "9");
        assert_eq!(
            room(
                &mut engine,
                "Object.create(Object.prototype, { x: { value: 1 } })",
            ),
            2,
        );
        engine
            .eval_script(
                "function Six() {
                     this.a = 1; this.b = 2; this.c = 3;
                     this.d = 4; this.e = 5; this.f = 6;
                 }
                 for (var i = 0; i < 10; i++) new Six(); 0",
            )
            .expect("warm six");
        assert_eq!(
            room(
                &mut engine,
                "Object.create(Six.prototype, { extra: { value: 1 } })",
            ),
            6,
        );
    }

    #[test]
    fn object_create_preserves_error_order_and_descriptor_side_effects() {
        let errors = crate::eval_fresh(
            "(() => {
                const log = [];
                try { Object.create(123, null); } catch (e) {
                    log.push(e.name + ':' + e.message.includes('prototype'));
                }
                try { Object.create(null, null); } catch (e) {
                    log.push(e.name + ':' + e.message.includes('prototype'));
                }
                return log.join('|');
            })()",
        )
        .expect("errors");
        assert_eq!(errors, "TypeError:true|TypeError:false");

        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "function C() { this.a = 1; this.b = 2; this.c = 3; this.d = 4; this.e = 5; }
                 var props = {};
                 Object.defineProperty(props, 'x', {
                     enumerable: true,
                     get() {
                         for (let i = 0; i < 10; i++) new C();
                         return { value: { label: 'v' + '1' }, enumerable: true };
                     },
                 });
                 Object.defineProperty(props, 'y', {
                     enumerable: true,
                     get() {
                         return { value: { label: 'v' + '2' }, enumerable: true };
                     },
                 }); 0",
            )
            .expect("setup props");
        assert_eq!(room(&mut engine, "Object.create(C.prototype, props)"), 6);
        let created = engine
            .eval_script(
                "probe.x.label + ',' + probe.y.label + ',' +
                 (Object.getPrototypeOf(probe) === C.prototype)",
            )
            .expect("created");
        assert_eq!(created, "v1,v2,true");

        let defined = crate::eval_fresh(
            "(() => {
                const target = Object.create(null);
                const props = {
                    a: { value: { n: 10 }, enumerable: true },
                    b: { value: { n: 20 }, enumerable: true },
                    c: { get() { return 30; }, enumerable: true },
                };
                Object.defineProperties(target, props);
                return target.a.n + target.b.n + target.c;
            })()",
        )
        .expect("defineProperties");
        assert_eq!(defined, "60");
    }

    #[test]
    fn derived_sampling_settles_and_keeps_learned_room_and_returns() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var A = class { constructor() { this.a = 1; } };
                 var B = class extends A {
                     constructor() { super(); this.b = 2; this.c = 3; this.d = 4; }
                 };
                 var C = class extends B {
                     constructor() { super(); this.e = 5; this.f = 6; this.g = 7; this.h = 8; }
                 };
                 var bProto = B.prototype, cProto = C.prototype; 0",
            )
            .expect("setup");
        assert_eq!(room(&mut engine, "new B()"), 8);
        assert_eq!(room(&mut engine, "new C()"), 8);
        let (b_proto, c_proto) = {
            let vm = &mut engine.realm_mut().vm;
            let b = vm.atoms.intern("bProto");
            let c = vm.atoms.intern("cProto");
            (
                vm.global_binding(b)
                    .expect("bProto")
                    .value
                    .as_object()
                    .expect("bProto obj"),
                vm.global_binding(c)
                    .expect("cProto")
                    .value
                    .as_object()
                    .expect("cProto obj"),
            )
        };
        assert_eq!(
            super::sampled_flag(&engine.realm().vm, b_proto),
            crate::vm::frame::FRAME_IS_SAMPLED
        );
        assert_eq!(
            super::sampled_flag(&engine.realm().vm, c_proto),
            crate::vm::frame::FRAME_IS_SAMPLED
        );
        engine
            .eval_script("for (let i = 0; i < 20; i++) { new B(); new C(); } 0")
            .expect("warm");
        assert_eq!(room(&mut engine, "new B()"), 4);
        assert_eq!(room(&mut engine, "new C()"), 8);
        assert_eq!(super::sampled_flag(&engine.realm().vm, b_proto), 0);
        assert_eq!(super::sampled_flag(&engine.realm().vm, c_proto), 0);

        let actual = crate::eval_fresh(
            r#"(() => {
                 const attempt = (f) => { try { return f(); } catch (e) { return e.name; } };
                 class Base { constructor(v) { this.a = v; } }
                 class Ret extends Base {
                     constructor(mode) {
                         if (mode === "obj_no_super") return { kind: "early" };
                         if (mode === "undef_no_super") return undefined;
                         if (mode === "prim_no_super") return 42;
                         super(1);
                         this.b = 2; this.c = 3; this.d = 4;
                         if (mode === "obj") return { kind: "late" };
                         if (mode === "prim") return 42;
                         if (mode === "null") return null;
                     }
                 }
                 class Plain {
                     constructor(mode) {
                         this.a = 1;
                         if (mode === "obj") return { kind: "plain" };
                         if (mode === "prim") return 42;
                         if (mode === "null") return null;
                     }
                 }
                 for (let i = 0; i < 16; i++) { new Ret("ok"); new Plain("ok"); }
                 return [
                     new Ret("ok").d,
                     new Ret("obj").kind,
                     new Ret("obj_no_super").kind,
                     attempt(() => new Ret("prim")),
                     attempt(() => new Ret("null")),
                     attempt(() => new Ret("undef_no_super")),
                     attempt(() => new Ret("prim_no_super")),
                     new Plain("ok").a,
                     new Plain("obj").kind,
                     new Plain("prim").a,
                     new Plain("null").a,
                 ].join("|");
             })()"#,
        )
        .expect("settled returns");
        assert_eq!(
            actual,
            "4|late|early|TypeError|TypeError|ReferenceError|TypeError|1|plain|1|1"
        );
    }
}
