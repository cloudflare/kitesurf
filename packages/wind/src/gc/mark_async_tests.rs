// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::{format, vec};
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::DefaultHost;
use crate::heap::data::{GEN_FLAG_INLINE_THIS, GenExtra};
use crate::heap::GeneratorData;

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
        let upval = scope
            .heap_mut()
            .alloc_upvalue(UpvalueCell::closed(Value::from_object(upval_obj)));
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
fn revisit_generators_marks_young_saved_values_and_skips_stale() {
    let mut heap = Heap::new();
    let mut hooks = NoopHostHooks;
    let (gen_live, gen_same, gen_stale, closure1, closure2, idx_live, idx_same, idx_stale) = {
        let mut scope = RootScope::new(&mut heap);
        let closure1 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(closure1);
        let closure2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(closure2);
        let gen_live = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        scope.root_obj(gen_live);
        let gen_same = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        scope.root_obj(gen_same);
        let gen_stale = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Generator));
        scope.root_obj(gen_stale);
        let idx_live = scope.heap_mut().generators.alloc_raw(GeneratorData {
            closure: Some(closure1),
            saved: Vec::new(),
            saved_stale: false,
            ..GeneratorData::default()
        });
        scope.heap_mut().set_payload(gen_live, u64::from(idx_live));
        let idx_same = scope.heap_mut().generators.alloc_raw(GeneratorData {
            closure: Some(closure1),
            saved: Vec::new(),
            saved_stale: false,
            ..GeneratorData::default()
        });
        scope.heap_mut().set_payload(gen_same, u64::from(idx_same));
        let idx_stale = scope.heap_mut().generators.alloc_raw(GeneratorData {
            closure: Some(closure2),
            saved: Vec::new(),
            saved_stale: false,
            ..GeneratorData::default()
        });
        scope
            .heap_mut()
            .set_payload(gen_stale, u64::from(idx_stale));
        (
            gen_live, gen_same, gen_stale, closure1, closure2, idx_live, idx_same, idx_stale,
        )
    };
    let roots = [
        Value::from_object(gen_live),
        Value::from_object(gen_same),
        Value::from_object(gen_stale),
    ];
    collect(&mut heap, &roots, &mut hooks);
    let (young_obj1, young_str, young_obj2, stale_only_obj) = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_val(Value::from_object(gen_live));
        scope.root_val(Value::from_object(gen_same));
        scope.root_val(Value::from_object(gen_stale));
        let young_obj1 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(young_obj1);
        let young_str = scope.heap_mut().alloc_latin1(b"young-gen-str");
        scope.root_val(Value::from_string(young_str));
        let young_obj2 = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(young_obj2);
        let stale_only_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(stale_only_obj);
        (young_obj1, young_str, young_obj2, stale_only_obj)
    };
    heap.generators.revise(idx_live, |data| {
        data.saved = vec![
            Value::from_object(young_obj1),
            Value::from_string(young_str),
        ];
        data.saved_stale = false;
    });
    heap.generators.note_write(idx_live);
    heap.generators.revise(idx_same, |data| {
        data.saved = vec![Value::from_object(young_obj2)];
        data.saved_stale = false;
    });
    heap.generators.note_write(idx_same);
    heap.generators.revise(idx_stale, |data| {
        data.saved = vec![Value::from_object(stale_only_obj)];
        data.saved_stale = true;
    });
    heap.generators.note_write(idx_stale);
    collect_young(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(gen_live) && heap.is_live(gen_same) && heap.is_live(gen_stale));
    assert!(heap.is_live(closure1) && heap.is_live(closure2));
    assert!(heap.is_live(young_obj1) && heap.is_live(young_obj2));
    assert!(heap.strings.get(young_str).is_some());
    assert!(!heap.is_live(stale_only_obj));
    assert!(heap.miscounted().is_empty());
    let reparked_obj = {
        let mut scope = RootScope::new(&mut heap);
        scope.root_val(Value::from_object(gen_live));
        scope.root_val(Value::from_object(gen_same));
        scope.root_val(Value::from_object(gen_stale));
        let reparked_obj = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(reparked_obj);
        reparked_obj
    };
    heap.generators.revise(idx_stale, |data| {
        data.saved = vec![Value::from_object(reparked_obj)];
        data.saved_stale = false;
    });
    heap.generators.note_write(idx_stale);
    collect_young(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(reparked_obj));
    collect(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(reparked_obj));
    assert!(heap.miscounted().is_empty());
    collect(&mut heap, &[], &mut hooks);
    assert!(!heap.is_live(gen_live) && !heap.is_live(gen_same) && !heap.is_live(gen_stale));
    assert!(!heap.is_live(closure1) && !heap.is_live(closure2));
    assert!(!heap.is_live(young_obj1) && !heap.is_live(young_obj2));
    assert!(heap.strings.get(young_str).is_none());
    assert!(!heap.is_live(stale_only_obj) && !heap.is_live(reparked_obj));
    assert!(heap.miscounted().is_empty());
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
