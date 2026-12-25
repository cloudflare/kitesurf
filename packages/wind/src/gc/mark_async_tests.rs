// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::DefaultHost;
use crate::heap::data::{GEN_FLAG_INLINE_THIS, GenExtra};
use crate::heap::GeneratorData;

fn alloc_array_values(heap: &mut Heap, values: &[Value]) -> ObjectId {
    let array = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
    let elements = heap.alloc_elements(ElementsKind::PackedValues(values.to_vec()));
    let mut header = heap.header(array);
    header.elements = Some(elements);
    header.shape = ShapeId::DENSE_ARRAY;
    heap.set_header(array, &header);
    array
}

fn build_batched_generators(
    heap: &mut Heap,
) -> (
    ObjectId,
    Vec<ObjectId>,
    Vec<ObjectId>,
    Vec<StringId>,
    ObjectId,
    ObjectId,
) {
    let mut scope = RootScope::new(heap);
    let mut live_gens = Vec::with_capacity(8);
    let mut targets = Vec::new();
    let mut saved_strs = Vec::new();
    for _ in 0..6 {
        let closure = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(closure);
        let saved_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(saved_obj);
        let saved_str = scope.heap_mut().alloc_latin1(b"generator-saved");
        scope.root_val(Value::from_string(saved_str));
        let upval_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(upval_obj);
        let yielded_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(yielded_obj);
        let generator = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        scope.root_obj(generator);
        let upval = scope.heap_mut().alloc_upvalue(UpvalueCell {
            value: Value::from_object(upval_obj),
            open: false,
        });
        let index = scope.heap_mut().generators.alloc_raw(GeneratorData {
            closure: Some(closure),
            saved: vec![Value::from_object(saved_obj), Value::from_string(saved_str)],
            extra: Some(Box::new(GenExtra {
                saved_upvalues: vec![(0, upval)],
                yielded: Value::from_object(yielded_obj),
                ..GenExtra::default()
            })),
            ..GeneratorData::default()
        });
        scope.heap_mut().set_payload(generator, u64::from(index));
        live_gens.push(generator);
        targets.extend([closure, saved_obj, upval_obj, yielded_obj]);
        saved_strs.push(saved_str);
    }
    for _ in 0..2 {
        let inline_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(inline_obj);
        let generator = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        let index = scope.heap_mut().generators.alloc_raw(GeneratorData {
            flags: GEN_FLAG_INLINE_THIS,
            pc: inline_obj.raw(),
            ..GeneratorData::default()
        });
        scope.heap_mut().set_payload(generator, u64::from(index));
        scope.root_obj(generator);
        live_gens.push(generator);
        targets.push(inline_obj);
    }
    let roots: Vec<Value> = live_gens.iter().map(|&id| Value::from_object(id)).collect();
    assert_eq!(roots.len(), 8);
    let root_arr = alloc_array_values(scope.heap_mut(), &roots);
    scope.root_obj(root_arr);
    let dead_saved = scope
        .heap_mut()
        .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    scope.root_obj(dead_saved);
    let dead_gen = scope
        .heap_mut()
        .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
    scope.root_obj(dead_gen);
    let index = scope.heap_mut().generators.alloc_raw(GeneratorData {
        saved: vec![Value::from_object(dead_saved)],
        ..GeneratorData::default()
    });
    scope.heap_mut().set_payload(dead_gen, u64::from(index));
    (
        root_arr, live_gens, targets, saved_strs, dead_gen, dead_saved,
    )
}

#[test]
fn plain_generator_fast_mark_keeps_saved_values_upvalues_and_microtasks() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (gen1, gen2, closure, saved_obj, saved_str, upval_obj, inline_obj) = {
        let mut scope = RootScope::new(&mut heap);
        let closure = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(closure);
        let saved_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(saved_obj);
        let saved_str = scope.heap_mut().alloc_latin1(b"generator-saved");
        scope.root_val(Value::from_string(saved_str));
        let upval_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(upval_obj);
        let gen1 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        scope.root_obj(gen1);
        let upval = scope.heap_mut().alloc_upvalue(UpvalueCell {
            value: Value::from_object(upval_obj),
            open: false,
        });
        let index = scope.heap_mut().generators.alloc_raw(GeneratorData {
            closure: Some(closure),
            saved: vec![Value::from_object(saved_obj), Value::from_string(saved_str)],
            extra: Some(Box::new(GenExtra {
                saved_upvalues: vec![(0, upval)],
                ..GenExtra::default()
            })),
            ..GeneratorData::default()
        });
        scope.heap_mut().set_payload(gen1, u64::from(index));
        let inline_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(inline_obj);
        let gen2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        scope.root_obj(gen2);
        let index2 = scope.heap_mut().generators.alloc_raw(GeneratorData {
            flags: GEN_FLAG_INLINE_THIS,
            pc: inline_obj.raw(),
            ..GeneratorData::default()
        });
        scope.heap_mut().set_payload(gen2, u64::from(index2));
        (
            gen1, gen2, closure, saved_obj, saved_str, upval_obj, inline_obj,
        )
    };
    let roots = [Value::from_object(gen1), Value::from_object(gen2)];
    for _ in 0..2 {
        collect_young(&mut heap, &roots, &mut hooks);
        collect(&mut heap, &roots, &mut hooks);
        assert!(heap.is_live(gen1) && heap.is_live(gen2));
        assert!(heap.is_live(closure) && heap.is_live(saved_obj));
        assert!(heap.strings.get(saved_str).is_some());
        assert!(heap.is_live(upval_obj) && heap.is_live(inline_obj));
        assert_eq!(heap.miscounted(), []);
    }
    collect(&mut heap, &[], &mut hooks);
    assert!(!heap.is_live(gen1) && !heap.is_live(gen2));
    assert!(!heap.is_live(closure) && !heap.is_live(saved_obj));
    assert!(heap.strings.get(saved_str).is_none());
    assert!(!heap.is_live(upval_obj) && !heap.is_live(inline_obj));
    assert_eq!(heap.miscounted(), []);
}

#[test]
fn inline_async_for_await_generators_survive_collections() {
    let mut engine = engine();
    let source = r#"
var __out = 'pending';
var __resolveGate;
const gate = new Promise(r => { __resolveGate = r; });
function launch() {
  const tasks = [];
  for (let i = 0; i < 16; i++) {
    const make = (n) => {
      const obj = { tag: 'obj-' + n };
      const text = 's-' + n + '-' + 'x'.repeat(40);
      let captured = n;
      return (async () => {
        const local = { obj, text, get: () => captured };
        const v = await gate;
        return local.obj.tag + ':' + local.text.length + ':' + local.get() + ':' + v;
      })();
    };
    tasks.push(make(i));
  }
  Promise.all(tasks).then(v => { __out = v.join(','); });
}
launch();
0
"#;
    assert_eq!(run(&mut engine, source), "0");
    for _ in 0..2 {
        engine.realm_mut().vm.collect_young(&mut DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        assert!(engine.realm().vm.heap.generators.accounting_exact());
    }
    assert_eq!(run(&mut engine, "__resolveGate(7); 0"), "0");
    let expected = (0..16)
        .map(|i| format!("obj-{i}:{}:{i}:7", format!("s-{i}-").len() + 40))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(run(&mut engine, "__out"), expected);
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn plain_generator_fast_mark_in_full_batched_drain_keeps_and_collects_graph() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    for _ in 0..24_000 {
        heap.alloc_object(SlabClass::Class3, ObjHeader::new(ObjectKind::Ordinary));
    }
    assert!(heap.cells.len() >= mark_full::MIN_PREFETCH_GRANULES);
    let (root_arr, live_gens, targets, saved_strs, dead_gen, dead_saved) =
        build_batched_generators(&mut heap);
    let roots = [Value::from_object(root_arr)];
    for _ in 0..2 {
        let stats = collect(&mut heap, &roots, &mut hooks);
        assert!(stats.full);
        for &id in &live_gens {
            assert!(heap.is_live(id));
        }
        for &id in &targets {
            assert!(heap.is_live(id));
        }
        for &id in &saved_strs {
            assert!(heap.strings.get(id).is_some());
        }
        assert!(!heap.is_live(dead_gen));
        assert!(!heap.is_live(dead_saved));
        assert!(heap.miscounted().is_empty());
        assert!(heap.generators.accounting_exact());
    }
    let stats = collect(&mut heap, &[], &mut hooks);
    assert!(stats.full);
    for &id in &live_gens {
        assert!(!heap.is_live(id));
    }
    for &id in &targets {
        assert!(!heap.is_live(id));
    }
    for &id in &saved_strs {
        assert!(heap.strings.get(id).is_none());
    }
    assert!(heap.miscounted().is_empty());
    assert!(heap.generators.accounting_exact());
}

#[test]
fn drain_full_in_marks_batched_plain_generators() {
    let mut dirty_heap = Heap::new();
    let (root_arr, live_gens, targets, _, dead_gen, dead_saved) =
        build_batched_generators(&mut dirty_heap);
    let mut work = Work::new();
    work.full = true;
    add_roots(&mut dirty_heap, &mut work, &[Value::from_object(root_arr)]);
    mark_full::drain_full_in(&mut dirty_heap, &mut work);
    assert!(work.gray.is_empty() && work.values.is_empty());
    for &id in &live_gens {
        assert!(dirty_heap.marks.contains(id.raw()));
        assert_ne!(dirty_heap.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
    }
    for &id in &targets {
        assert!(dirty_heap.marks.contains(id.raw()));
    }
    assert!(!dirty_heap.marks.contains(dead_gen.raw()));
    assert!(!dirty_heap.marks.contains(dead_saved.raw()));

    let mut old_heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (root_arr, live_gens, targets, _, dead_gen, dead_saved) =
        build_batched_generators(&mut old_heap);
    let stats = collect(&mut old_heap, &[Value::from_object(root_arr)], &mut hooks);
    assert!(stats.full);
    assert!(!old_heap.is_live(dead_gen) && !old_heap.is_live(dead_saved));
    let mut work = Work::new();
    work.full = true;
    add_roots(&mut old_heap, &mut work, &[Value::from_object(root_arr)]);
    mark_full::drain_full_in(&mut old_heap, &mut work);
    assert!(work.gray.is_empty() && work.values.is_empty());
    for &id in &live_gens {
        assert!(old_heap.marks.contains(id.raw()));
        assert_ne!(old_heap.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
    }
    for &id in &targets {
        assert!(old_heap.marks.contains(id.raw()));
    }
}
