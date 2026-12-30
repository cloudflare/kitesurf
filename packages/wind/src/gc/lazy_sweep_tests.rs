// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec;
use alloc::vec::Vec;

use super::{collect, collect_due, collect_young};
use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass, WeakRefData};
use crate::host::{HostHandle, HostHooks, NoopHostHooks};
use crate::value::{ObjectId, Value};
use crate::{DefaultHost, Engine};

fn object(heap: &mut Heap) -> ObjectId {
    heap.alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary))
}

fn keep_objects(heap: &mut Heap, count: usize) {
    for _ in 0..count {
        let id = object(heap);
        heap.roots.push(Value::from_object(id));
    }
}

fn waste_objects(heap: &mut Heap, count: usize) -> ObjectId {
    let mut last = None;
    for _ in 0..count {
        last = Some(object(heap));
    }
    last.expect("at least one object")
}

fn keep_strings(heap: &mut Heap, count: usize, bytes: &[u8]) {
    for _ in 0..count {
        let id = heap.alloc_latin1(bytes);
        heap.roots.push(Value::from_string(id));
    }
}

fn waste_strings(heap: &mut Heap, count: usize, bytes: &[u8]) {
    for _ in 0..count {
        heap.alloc_latin1(bytes);
    }
}

const CACHE_SCRIPT: &str = "
    var o1 = { a: 1, b: 2 };
    var o2 = { p: 1, q: 2 };
    var keptKeys = Object.keys(o1);
    'x,y,z'.split(',');
    var keptSplit = 'x,y,z'.split(',');
    var deadKeys = Object.keys(o2);
    'm,n,o'.split(',');
    var deadSplit = 'm,n,o'.split(',');
    function checkLive() {
      var k = Object.keys(o1);
      var s = 'x,y,z'.split(',');
      var m = 'm,n,o'.split(',');
      return keptKeys.join(',') + '|' + keptSplit.join(',') + '|'
        + k.join(',') + '|' + s.join(',') + '|' + m.join(',');
    }
    function mutateAndCheck() {
      var k = Object.keys(o1);
      k[0] = 'A';
      var s = 'x,y,z'.split(',');
      s.push('w');
      return k.join(',') + '|' + s.join(',') + '|'
        + keptKeys.join(',') + '|' + keptSplit.join(',');
    }
    0
";

#[test]
fn lazy_sweep_defers_work_bumps_caches_and_sweeps_on_demand_and_steps() {
    let mut heap = Heap::new();
    let kept_id = object(&mut heap);
    heap.roots.push(Value::from_object(kept_id));
    keep_objects(&mut heap, 9_999);
    let dead_id = waste_objects(&mut heap, 180_000);
    keep_strings(&mut heap, 5_000, b"live_string_payload_0123456789");
    waste_strings(&mut heap, 40_000, b"dead_string_payload_0123456789");
    let epoch_before = heap.shapes.global_proto_epoch();
    let gc_before = heap.gc_count();
    collect_due(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.unswept.is_some());
    assert!(heap.strings.unswept.is_some());
    assert!(heap.shapes.global_proto_epoch() > epoch_before);
    assert_eq!(heap.gc_count(), gc_before + 1);
    assert!(heap.is_live(kept_id));
    assert!(!heap.is_live(dead_id));
    assert!(heap.miscounted().is_empty());
    let mut young_objects = Vec::new();
    for _ in 0..200 {
        let id = object(&mut heap);
        heap.roots.push(Value::from_object(id));
        young_objects.push(id);
    }
    let mut young_strings = Vec::new();
    for _ in 0..200 {
        let id = heap.alloc_latin1(b"young_on_demand_string_payload");
        heap.roots.push(Value::from_string(id));
        young_strings.push(id);
    }
    assert!(heap.miscounted().is_empty());
    let mut steps = 0;
    while heap.unswept.is_some() {
        heap.sweep_step();
        steps += 1;
        assert!(
            cfg!(feature = "lazy_sweep_zeal") || steps <= 200,
            "steps {steps}"
        );
    }
    assert!(heap.unswept.is_none());
    assert!(heap.strings.unswept.is_none());
    assert_eq!(heap.gc_count(), gc_before + 1);
    assert!(heap.is_live(kept_id));
    assert!(!heap.is_live(dead_id));
    assert!(young_objects.iter().all(|&id| heap.is_live(id)));
    assert!(
        young_strings
            .iter()
            .all(|&id| heap.strings.get(id).is_some())
    );
    assert!(heap.miscounted().is_empty());
}

#[test]
fn young_allocations_during_lazy_sweep_survive_end_and_die_on_next_young_gc() {
    let mut heap = Heap::new();
    keep_objects(&mut heap, 1_000);
    waste_objects(&mut heap, 190_000);
    waste_strings(&mut heap, 50_000, b"dead_string_payload_0123456789");
    collect_due(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.unswept.is_some());
    assert!(heap.strings.unswept.is_some());
    let base = heap.roots.push_frame();
    let young_obj = object(&mut heap);
    let young_str = heap.alloc_latin1(b"young_during_lazy_sweep_payload");
    heap.roots.push(Value::from_object(young_obj));
    heap.roots.push(Value::from_string(young_str));
    while heap.unswept.is_some() {
        heap.sweep_step();
    }
    assert!(heap.is_live(young_obj));
    assert!(heap.strings.get(young_str).is_some());
    heap.roots.pop_frame(base);
    collect_young(&mut heap, &[], &mut NoopHostHooks);
    assert!(!heap.is_live(young_obj));
    assert!(heap.strings.get(young_str).is_none());
    assert!(heap.miscounted().is_empty());
}

#[test]
fn explicit_collect_completes_active_lazy_sweep_cleanly() {
    let mut heap = Heap::new();
    keep_objects(&mut heap, 1_000);
    waste_objects(&mut heap, 190_000);
    waste_strings(&mut heap, 40_000, b"dead_string_payload_0123456789");
    collect_due(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.unswept.is_some());
    collect(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.unswept.is_none());
    assert!(heap.strings.unswept.is_none());
    assert_eq!(heap.object_count(), 1_000);
    assert!(heap.miscounted().is_empty());
}

struct RecordingHost(Vec<HostHandle>);

impl HostHooks<()> for RecordingHost {
    fn on_host_object_swept(&mut self, h: HostHandle) {
        self.0.push(h);
    }
}

#[test]
fn host_wrappers_fall_back_to_eager_sweep_even_on_large_heaps() {
    let mut heap = Heap::new();
    waste_objects(&mut heap, 190_000);
    let mut header = ObjHeader::new(ObjectKind::Host);
    header.payload = u64::from(HostHandle::new(42).raw());
    heap.alloc_object(SlabClass::Class4, header);
    heap.external.add_wrapper();
    let mut host = RecordingHost(Vec::new());
    collect_due(&mut heap, &[], &mut host);
    assert!(heap.unswept.is_none());
    assert_eq!(host.0, vec![HostHandle::new(42)]);
    assert!(heap.miscounted().is_empty());
}

struct RecordingDomHost(Vec<u64>);

impl HostHooks<()> for RecordingDomHost {
    fn on_dom_node_swept(&mut self, payload: u64) {
        self.0.push(payload);
    }
}

#[test]
fn dom_nodes_fall_back_to_eager_sweep_even_on_large_heaps() {
    let mut heap = Heap::new();
    waste_objects(&mut heap, 190_000);
    let mut header = ObjHeader::new(ObjectKind::DomNode);
    header.payload = 42;
    heap.alloc_object(SlabClass::Class0, header);
    heap.external.add_dom_node();
    let mut host = RecordingDomHost(Vec::new());
    collect_due(&mut heap, &[], &mut host);
    assert!(heap.unswept.is_none());
    assert_eq!(host.0, vec![42]);
    assert!(!heap.external.has_dom_nodes());
    assert!(heap.miscounted().is_empty());

    let mut uncounted = ObjHeader::new(ObjectKind::DomNode);
    uncounted.payload = 43;
    let id = heap.alloc_object(SlabClass::Class0, uncounted);
    heap.roots.push(Value::from_object(id));
    let miscounted = heap.miscounted();
    assert!(
        miscounted
            .iter()
            .any(|&(name, counted, live)| name == "dom_nodes" && counted == 0 && live == 1),
        "{miscounted:?}"
    );
}

#[test]
fn lazy_sweep_invalidates_own_keys_and_split_cache_and_frees_shared_elements_once() {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(CACHE_SCRIPT).expect("setup");
    {
        let vm = &mut engine.realm_mut().vm;
        let base = vm.heap.roots.push_frame();
        for _ in 0..190_000 {
            let id = vm
                .heap
                .alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
            vm.heap.roots.push(Value::from_object(id));
        }
        vm.collect_young(&mut DefaultHost);
        vm.eval_source(
            "deadKeys = null; deadSplit = null; o2 = null; 0",
            &mut DefaultHost,
        )
        .expect("drop dead");
        vm.heap.roots.pop_frame(base);
        let epoch_before = vm.heap.shapes.global_proto_epoch();
        let gc_before = vm.heap.gc_count();
        vm.collect_due(&mut DefaultHost);
        assert!(vm.heap.unswept.is_some());
        assert!(vm.heap.shapes.global_proto_epoch() > epoch_before);
        assert_eq!(vm.heap.gc_count(), gc_before + 1);
    }
    let live = "a,b|x,y,z|a,b|x,y,z|m,n,o";
    let mutated = "A,b|x,y,z,w|a,b|x,y,z";
    assert_eq!(engine.eval_script("checkLive()").expect("live"), live);
    assert_eq!(
        engine.eval_script("mutateAndCheck()").expect("mutate"),
        mutated
    );
    {
        let vm = &mut engine.realm_mut().vm;
        while vm.heap.unswept.is_some() {
            vm.heap.sweep_step();
        }
        assert!(vm.heap.unswept.is_none());
        assert!(vm.heap.strings.unswept.is_none());
        assert!(vm.heap.miscounted().is_empty());
    }
    assert_eq!(engine.eval_script("checkLive()").expect("live"), live);
}

#[test]
fn overflow_buffer_allocation_sweeps_unswept_pages_on_demand() {
    let mut heap = Heap::new();
    let kept_id = object(&mut heap);
    heap.roots.push(Value::from_object(kept_id));
    keep_objects(&mut heap, 999);
    waste_objects(&mut heap, 180_000);
    for _ in 0..64 {
        let id = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        let overflow = heap.alloc_overflow(&[Value::from_i32(7); 128]);
        let mut header = heap.header(id);
        header.aux = overflow.raw();
        heap.set_header(id, &header);
    }
    collect_due(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.unswept.is_some());
    let pages_before = heap.page_class.len();
    let reused = heap.alloc_overflow(&[Value::from_i32(9); 128]);
    let mut header = heap.header(kept_id);
    header.aux = reused.raw();
    heap.set_header(kept_id, &header);
    assert_eq!(heap.page_class.len(), pages_before);
    heap.complete_sweep();
    assert!(heap.unswept.is_none());
    assert!(heap.miscounted().is_empty());
}

#[test]
fn regexp_string_id_cache_invalidates_across_lazy_sweep() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var deadSrc = ['dead_pat', '0123456789'].join('_');
        new RegExp(deadSrc).test('dead_pat_0123456789')";
    assert_eq!(engine.eval_script(setup).expect("setup"), "true");
    {
        let vm = &mut engine.realm_mut().vm;
        let base = vm.heap.roots.push_frame();
        for _ in 0..190_000 {
            let id = vm
                .heap
                .alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
            vm.heap.roots.push(Value::from_object(id));
        }
        for _ in 0..40_000 {
            let id = vm.heap.alloc_latin1(b"dead_regexp_filler_0123456789");
            vm.heap.roots.push(Value::from_string(id));
        }
        vm.collect_young(&mut DefaultHost);
        vm.eval_source("deadSrc = null; 0", &mut DefaultHost)
            .expect("drop dead");
        vm.heap.roots.pop_frame(base);
        vm.collect_due(&mut DefaultHost);
        assert!(vm.heap.unswept.is_some());
        assert!(vm.heap.strings.unswept.is_some());
    }
    let action = "var liveSrc = ['live_pat', '0123456789'].join('_');
        new RegExp(liveSrc).test('live_pat_0123456789') + ','
        + new RegExp(liveSrc).test('dead_pat_0123456789')";
    assert_eq!(engine.eval_script(action).expect("action"), "true,false");
    {
        let vm = &mut engine.realm_mut().vm;
        while vm.heap.unswept.is_some() {
            vm.heap.sweep_step();
        }
        assert!(vm.heap.miscounted().is_empty());
    }
}

#[test]
fn detach_array_buffer_mid_lazy_sweep_skips_dead_unswept_dataview() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var buf = new ArrayBuffer(16); var dv1 = new DataView(buf);
        var dv2 = new DataView(buf); dv1.setFloat64(0, 1.5); dv2.getFloat64(0); 0";
    engine.eval_script(setup).expect("setup");
    {
        let vm = &mut engine.realm_mut().vm;
        let base = vm.heap.roots.push_frame();
        for _ in 0..190_000 {
            let id = vm
                .heap
                .alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
            vm.heap.roots.push(Value::from_object(id));
        }
        vm.collect_young(&mut DefaultHost);
        vm.eval_source("dv2 = null; 0", &mut DefaultHost)
            .expect("drop dead view");
        vm.heap.roots.pop_frame(base);
        vm.collect_due(&mut DefaultHost);
        assert!(vm.heap.unswept.is_some());
    }
    let action = "buf.transfer(); var errName = 'bad';
        try { dv1.getFloat64(0); } catch (e) { errName = e.name; } errName";
    assert_eq!(engine.eval_script(action).expect("detach"), "TypeError");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut DefaultHost);
        assert!(vm.heap.unswept.is_none());
        assert!(vm.heap.miscounted().is_empty());
    }
}

#[test]
fn array_buffer_pace_excludes_buffers_from_room_and_tracks_freed_buffers() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var keptBuf = new ArrayBuffer(8 * 1024 * 1024);
        var deadBuf = new ArrayBuffer(8 * 1024 * 1024);
        new Uint8Array(keptBuf)[keptBuf.byteLength - 1] = 1;
        new Uint8Array(deadBuf)[deadBuf.byteLength - 1] = 1; 0";
    engine.eval_script(setup).expect("setup");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        let base = vm.heap.roots.push_frame();
        for _ in 0..190_000 {
            let id = vm
                .heap
                .alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
            vm.heap.roots.push(Value::from_object(id));
        }
        vm.collect_young(&mut DefaultHost);
        vm.eval_source("deadBuf = null; 0", &mut DefaultHost)
            .expect("drop dead buffer");
        vm.heap.roots.pop_frame(base);
        vm.collect_due(&mut DefaultHost);
        assert!(vm.heap.unswept.is_some());
        assert!(!vm.heap.gc_due());
    }
    {
        let vm = &mut engine.realm_mut().vm;
        while vm.heap.unswept.is_some() {
            vm.heap.sweep_step();
        }
        assert!(vm.heap.unswept.is_none());
        assert_eq!(vm.heap.buffer_bytes(), 8 * 1024 * 1024);
        assert!(!vm.heap.gc_due());
        assert!(vm.heap.miscounted().is_empty());
    }
    engine
        .eval_script(
            "var extraBuf = new ArrayBuffer(2 * 1024 * 1024); \
             new Uint8Array(extraBuf)[extraBuf.byteLength - 1] = 1; 0",
        )
        .expect("extra buffer");
    let vm = &mut engine.realm_mut().vm;
    assert_eq!(vm.heap.buffer_bytes(), 10 * 1024 * 1024);
    assert!(!vm.heap.gc_due());
}

#[test]
fn weak_ref_survives_lazy_sweep_and_dead_weak_ref_target_excluded_from_gray_graph() {
    let mut heap = Heap::new();
    let target = object(&mut heap);
    heap.roots.push(Value::from_object(target));
    let live_raw = heap.weak_refs.alloc_raw(WeakRefData {
        target: Some(Value::from_object(target)),
    });
    let mut live_header = ObjHeader::new(ObjectKind::WeakRef);
    live_header.payload = u64::from(live_raw);
    let live_weak = heap.alloc_object(SlabClass::Class0, live_header);
    heap.roots.push(Value::from_object(live_weak));
    let dead_target = object(&mut heap);
    let dead_raw = heap.weak_refs.alloc_raw(WeakRefData {
        target: Some(Value::from_object(dead_target)),
    });
    let mut dead_header = ObjHeader::new(ObjectKind::WeakRef);
    dead_header.payload = u64::from(dead_raw);
    heap.alloc_object(SlabClass::Class0, dead_header);
    waste_objects(&mut heap, 190_000);
    collect_due(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.unswept.is_some());
    assert_eq!(
        heap.weak_refs
            .get_raw(live_raw)
            .and_then(|data| data.target),
        Some(Value::from_object(target))
    );
    let snapshot = heap.export_gray_graph(&[]);
    assert!(snapshot.edges.len() <= heap.object_count());
    heap.complete_sweep();
    assert!(heap.miscounted().is_empty());
}
