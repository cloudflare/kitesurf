// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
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
