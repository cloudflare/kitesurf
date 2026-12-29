// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared copy-on-write array construction for cached built-in results.

use alloc::vec::Vec;

use crate::heap::{
    ElementsKind, FLAG_EXTENSIBLE, FLAG_SHARED_ELEMENTS, ObjHeader, ObjectKind, SlabClass,
};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use crate::vm::Vm;

/// Largest array length eligible for copy-on-write sharing; larger splits and key lists
/// stay unshared so mutating them never duplicates a large element buffer in old gen.
pub(crate) const MAX_SHARED_ELEMENTS_LEN: usize = 64;

/// Allocates the hidden owner array that owns the elements of cached shared arrays.
/// Its prototype is empty so only the shared result arrays are visible to scripts.
pub(crate) fn alloc_shared_owner_empty(vm: &mut Vm) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.flags = FLAG_EXTENSIBLE;
    vm.rooted_alloc_object(SlabClass::Class0, header)
}

/// Allocates an array sharing `elements` with `owner` until its first mutation.
/// Roots `owner` across the allocation so `gc_zeal` cannot free it before linking.
pub(crate) fn alloc_shared_array(vm: &mut Vm, owner: ObjectId, elements: ElementsId) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = vm.intrinsics.array_proto;
    header.elements = Some(elements);
    header.payload = u64::from(owner.raw());
    header.flags = FLAG_EXTENSIBLE | FLAG_SHARED_ELEMENTS;
    #[cfg(feature = "gc_zeal")]
    let id = {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(owner));
        let id = vm.heap.alloc_object(SlabClass::Class0, header);
        vm.exit_roots(base);
        id
    };
    #[cfg(not(feature = "gc_zeal"))]
    let id = vm.heap.alloc_object(SlabClass::Class0, header);
    vm.heap.elements.mark_shared(elements);
    Value::from_object(id)
}

/// Finalizes `parts` into a shared COW array when `share` is true and the length fits the
/// sharing cap; otherwise turns `holder` into an ordinary array with no extra allocation.
pub(crate) fn finish_split_array(
    vm: &mut Vm,
    holder: ObjectId,
    parts: Vec<Value>,
    share: bool,
) -> (Value, Option<(ObjectId, ElementsId)>) {
    let len = parts.len();
    let mut header = vm.heap.header(holder);
    if len == 0 {
        header.proto = vm.intrinsics.array_proto;
        vm.heap.set_header(holder, &header);
        return (Value::from_object(holder), None);
    }
    let kind = if len == 1 {
        ElementsKind::InlineValue(parts[0])
    } else {
        ElementsKind::PackedValues(parts)
    };
    let elements = vm.heap.alloc_elements(kind);
    header.elements = Some(elements);
    if share && len <= MAX_SHARED_ELEMENTS_LEN {
        vm.heap.set_header(holder, &header);
        let array = alloc_shared_array(vm, holder, elements);
        return (array, Some((holder, elements)));
    }
    header.proto = vm.intrinsics.array_proto;
    vm.heap.set_header(holder, &header);
    (Value::from_object(holder), None)
}

#[cfg(test)]
mod tests {
    use alloc::{format, vec};
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use crate::heap::{ElementsKind, FLAG_SHARED_ELEMENTS};
    use crate::value::{ObjectId, Value};
    use crate::vm::Vm;
    use crate::{DefaultHost, Engine, eval_fresh};

    fn run(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}\n{source}"))
    }

    fn global_object(vm: &mut Vm, name: &str) -> ObjectId {
        let atom = vm.atoms.intern(name);
        vm.global_binding(atom)
            .and_then(|binding| binding.value.as_object())
            .unwrap_or_else(|| panic!("missing global object {name}"))
    }

    fn collect_all_and_check(engine: &mut Engine) {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut DefaultHost);
        let roots = vm.collect_roots();
        crate::gc::collect(&mut vm.heap, &roots, &mut DefaultHost);
        assert!(
            vm.heap.miscounted().is_empty(),
            "{:?}",
            vm.heap.miscounted()
        );
    }

    #[test]
    fn keys_and_split_share_elements_until_mutated() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var o = { a: 1, b: 2, c: 3 }; \
                 var k1 = Object.keys(o), k2 = Object.keys(o); \
                 'x,y,z'.split(','); \
                 var s1 = 'x,y,z'.split(','), s2 = 'x,y,z'.split(','); 0",
            )
            .expect("setup");
        let (k1, k2, s1, s2) = {
            let vm = &mut engine.realm_mut().vm;
            (
                global_object(vm, "k1"),
                global_object(vm, "k2"),
                global_object(vm, "s1"),
                global_object(vm, "s2"),
            )
        };
        assert_ne!(k1, k2);
        assert_ne!(s1, s2);
        {
            let vm = &engine.realm().vm;
            for (left, right) in [(k1, k2), (s1, s2)] {
                let left_header = vm.heap.header(left);
                let right_header = vm.heap.header(right);
                assert!(left_header.elements.is_some());
                assert!(right_header.elements.is_some());
                if !cfg!(feature = "gc_zeal") {
                    assert_ne!(left_header.flags & FLAG_SHARED_ELEMENTS, 0);
                    assert_ne!(right_header.flags & FLAG_SHARED_ELEMENTS, 0);
                    assert_eq!(left_header.elements, right_header.elements);
                }
            }
        }
        engine
            .eval_script("k1[1] = 'X'; s1.push('w'); 0")
            .expect("mutate");
        {
            let vm = &engine.realm().vm;
            let k1_header = vm.heap.header(k1);
            let k2_header = vm.heap.header(k2);
            let s1_header = vm.heap.header(s1);
            let s2_header = vm.heap.header(s2);
            assert_eq!(k1_header.flags & FLAG_SHARED_ELEMENTS, 0);
            assert_eq!(k1_header.payload, 0);
            assert_ne!(k1_header.elements, k2_header.elements);
            assert_eq!(s1_header.flags & FLAG_SHARED_ELEMENTS, 0);
            assert_eq!(s1_header.payload, 0);
            assert_ne!(s1_header.elements, s2_header.elements);
        }
        assert_eq!(
            engine
                .eval_script("k2.join(',') + '|' + s2.join(',')")
                .expect("read"),
            "a,b,c|x,y,z"
        );
    }

    #[test]
    fn keys_copy_on_write_across_all_mutators() {
        let source = r#"(() => {
  const o = { a: 1, b: 2, c: 3 };
  const k1 = Object.keys(o), k2 = Object.keys(o);
  if (!(k1 !== k2 && Object.isFrozen(k1) === false &&
        Object.isSealed(k1) === false && Object.isExtensible(k1) === true)) {
    throw new Error('identity/descriptors');
  }
  const out = [];
  { const a = Object.keys(o); a[1] = 'X'; out.push(a.join(',')); }
  { const b = Object.keys(o); b.push('d'); out.push(b.join(',')); }
  { const c = Object.keys(o); const popped = c.pop();
    out.push(c.join(',') + '/' + popped); }
  { const d = Object.keys(o); const shifted = d.shift();
    out.push(d.join(',') + '/' + shifted); }
  { const e = Object.keys(o); e.unshift('z'); out.push(e.join(',')); }
  { const f = Object.keys(o); f.splice(1, 1, 'm', 'n'); out.push(f.join(',')); }
  { const g = Object.keys(o); g.reverse(); out.push(g.join(',')); }
  { const h = Object.keys(o);
    h.sort((x, y) => y.localeCompare(x)); out.push(h.join(',')); }
  { const i = Object.keys(o); i.fill('q', 1, 2); out.push(i.join(',')); }
  { const j = Object.keys(o); j.copyWithin(0, 1); out.push(j.join(',')); }
  { const k = Object.keys(o); k.length = 1; out.push(k.join(',')); }
  { const l = Object.keys(o); delete l[1];
    out.push(l.hasOwnProperty(1) + '/' + l.join(',')); }
  { const m = Object.keys(o);
    Object.defineProperty(m, 0, { value: 'Z', writable: false });
    out.push(m.join(',') + '/' +
      Object.getOwnPropertyDescriptor(m, 0).writable); }
  { const n = Object.keys(o); Reflect.set(n, 2, 'R');
    Reflect.deleteProperty(n, 0);
    out.push((0 in n) + '/' + n.join(',')); }
  { const p = Object.keys(o); Object.seal(p); p[0] = 'S';
    out.push(p.join(',') + '/' + Object.isSealed(p)); }
  { const q = Object.keys(o); Object.freeze(q); q[0] = 'F';
    out.push(q.join(',') + '/' + Object.isFrozen(q)); }
  out.push(Object.keys(o).join(','));
  return out.join(';');
})()"#;
        assert_eq!(
            run(source),
            "a,X,c;a,b,c,d;a,b/c;b,c/a;z,a,b,c;a,m,n,c;c,b,a;c,b,a;a,q,c;b,c,c;a;\
             false/a,,c;Z,b,c/false;false/,b,R;S,b,c/true;a,b,c/true;a,b,c"
        );
    }

    #[test]
    fn keys_strict_edges_and_length_changes() {
        let source = r#""use strict";
(() => {
  const o = { c: 1, a: 2, b: 3 };
  const out = [];
  const a1 = Object.keys(o);
  a1.sort();
  out.push(a1.join(','));
  const a2 = Object.keys(o);
  a2.length = 5;
  out.push(a2.length + '/' + (4 in a2) + '/' + a2.join(','));
  const a3 = Object.keys(o);
  a3[5] = 'end';
  out.push(a3.length + '/' + (4 in a3) + '/' + a3[5]);
  const a4 = Object.keys(o);
  Object.defineProperty(a4, 'length', { value: 1, writable: false });
  out.push(a4.length + '/' + a4[0] + '/' +
    Object.getOwnPropertyDescriptor(a4, 'length').writable);
  const f = Object.keys(o);
  Object.freeze(f);
  let threw = false;
  try { f[0] = 'x'; } catch (e) { threw = e instanceof TypeError; }
  out.push(threw + '/' + f.join(','));
  out.push(Object.keys(o).join(','));
  return out.join(';');
})()"#;
        assert_eq!(
            run(source),
            "a,b,c;5/false/c,a,b,,;6/false/end;1/c/false;true/c,a,b;c,a,b"
        );
    }

    #[test]
    fn split_copy_on_write_limits_and_separators() {
        let source = r#"(() => {
  'x,y,z'.split(',');
  'x,y,z'.split(',', 2);
  'x,y,z'.split(',', -1);
  'ab::cd::ef'.split('::');
  'abc'.split('');
  const a = 'x,y,z'.split(','), b = 'x,y,z'.split(',');
  const out = [];
  out.push(a !== b);
  out.push(Object.isFrozen(a));
  out.push(Object.isExtensible(a));
  a[0] = 'A';
  out.push(a.join(','));
  const c = 'x,y,z'.split(',');
  c.push('w');
  out.push(c.join(','));
  const d = 'x,y,z'.split(',', 2);
  d.reverse();
  out.push(d.join(','));
  const e = 'x,y,z'.split(',', -1);
  delete e[1];
  out.push(e.hasOwnProperty(1) + '/' + e.join(','));
  out.push(b.join(','));
  const f = 'ab::cd::ef'.split('::');
  f[1] = 'XX';
  out.push(f.join(','));
  const g = 'ab::cd::ef'.split('::');
  out.push(g.join(','));
  const h = 'abc'.split('');
  h.pop();
  out.push(h.join(','));
  const i = 'abc'.split('');
  out.push(i.join(','));
  return out.join(';');
})()"#;
        assert_eq!(
            run(source),
            "true;false;true;A,y,z;x,y,z,w;y,x;false/x,,z;x,y,z;ab,XX,ef;ab,cd,ef;a,b;a,b,c"
        );
    }

    #[test]
    fn shared_arrays_survive_gc_and_keep_accounting_exact() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var o = { a: 1, b: 2, c: 3 }; \
                 var liveKeys = Object.keys(o); \
                 var liveSplit = 'p,q,r'.split(','); \
                 var temp; \
                 for (var i = 0; i < 200; i++) { \
                     temp = Object.keys(o); \
                     temp = 'p,q,r'.split(','); \
                 } \
                 temp = null; 0",
            )
            .expect("setup");
        collect_all_and_check(&mut engine);
        assert_eq!(
            engine
                .eval_script("liveKeys.join(',') + '|' + liveSplit.join(',')")
                .expect("values"),
            "a,b,c|p,q,r"
        );
        engine
            .eval_script("liveKeys[1] = 'B'; liveSplit.push('s'); 0")
            .expect("mutate old shared arrays");
        collect_all_and_check(&mut engine);
        assert_eq!(
            engine
                .eval_script(
                    "liveKeys.join(',') + '|' + liveSplit.join(',') + '|' + \
                     Object.keys(o).join(',') + '|' + 'p,q,r'.split(',').join(',')",
                )
                .expect("values after"),
            "a,B,c|p,q,r,s|a,b,c|p,q,r"
        );
        let mut other = Engine::new().expect("engine");
        assert_eq!(
            other
                .eval_script(
                    "var o2 = { a: 1, b: 2, c: 3 }; var k = Object.keys(o2); \
                     k[1] = 'Z'; k.join(',') + '|' + Object.keys(o2).join(',')",
                )
                .expect("other realm"),
            "a,Z,c|a,b,c"
        );
        assert_eq!(
            engine
                .eval_script("liveKeys.join(',') + '|' + liveSplit.join(',')")
                .expect("first realm"),
            "a,B,c|p,q,r,s"
        );
    }

    #[test]
    fn dead_shared_array_leaves_sibling_live_until_both_die() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var o = { a: 1, b: 2, c: 3 }; \
                 var k1 = Object.keys(o), k2 = Object.keys(o); \
                 'x,y,z'.split(','); \
                 var s1 = 'x,y,z'.split(','), s2 = 'x,y,z'.split(','); 0",
            )
            .expect("setup");
        let (k1, k2, s1, s2) = {
            let vm = &mut engine.realm_mut().vm;
            (
                global_object(vm, "k1"),
                global_object(vm, "k2"),
                global_object(vm, "s1"),
                global_object(vm, "s2"),
            )
        };
        let (k_elems, s_elems) = {
            let vm = &engine.realm().vm;
            let k_elems = vm.heap.header(k2).elements.expect("k2 elements");
            let s_elems = vm.heap.header(s2).elements.expect("s2 elements");
            if !cfg!(feature = "gc_zeal") {
                assert_eq!(vm.heap.header(k1).elements, Some(k_elems));
                assert_eq!(vm.heap.header(s1).elements, Some(s_elems));
            }
            (k_elems, s_elems)
        };
        engine
            .eval_script("k1 = null; s1 = null; 0")
            .expect("drop first pair");
        collect_all_and_check(&mut engine);
        assert_eq!(
            engine
                .eval_script("k2.join(',') + '|' + s2.join(',')")
                .expect("surviving siblings"),
            "a,b,c|x,y,z"
        );
        {
            let vm = &engine.realm().vm;
            assert!(vm.heap.elements.get(k_elems).is_some());
            assert!(vm.heap.elements.get(s_elems).is_some());
            assert!(
                vm.heap.miscounted().is_empty(),
                "{:?}",
                vm.heap.miscounted()
            );
        }
        engine
            .eval_script("k2 = null; s2 = null; 0")
            .expect("drop second pair");
        collect_all_and_check(&mut engine);
        {
            let vm = &engine.realm().vm;
            assert!(vm.heap.elements.get(k_elems).is_none());
            assert!(vm.heap.elements.get(s_elems).is_none());
            assert!(
                vm.heap.miscounted().is_empty(),
                "{:?}",
                vm.heap.miscounted()
            );
        }
    }

    #[test]
    fn split_coerced_separator_and_source_survive_gc_and_reuse() {
        assert_eq!(
            run(r#"[
              JSON.stringify(["ab".split(), "ab".split(undefined, 0), "anullb".split(null)]),
              "anullb".split(null).join("|"),
              "anullb".split(null).join("|"),
              "a123b123c".split(123).join("|"),
              "a123b123c".split(123).join("|"),
              "a123b123c".split(123).join("|"),
              "x--y--z".split({ toString() { return "-" + "-"; } }).join("|"),
              "x--y--z".split({ toString() { return "-" + "-"; } }).join("|"),
              "x--y--z".split({ toString() { return "-" + "-"; } }).join("|"),
              String.prototype.split.call(
                { toString() { return "p" + "::q::r"; } },
                { toString() { return ":" + ":"; } }
              ).join("|"),
            ].join(";")"#),
            "[[\"ab\"],[],[\"a\",\"b\"]];a|b;a|b;a|b|c;a|b|c;a|b|c;x|y|z;x|y|z;x|y|z;p|q|r"
        );
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("var src = 'aa' + '--bb--cc', sep = '-' + '-'; 0")
            .expect("strings");
        for _ in 0..3 {
            assert_eq!(
                engine
                    .eval_script("src.split(sep).join('|')")
                    .expect("split cache warm"),
                "aa|bb|cc"
            );
        }
        engine
            .eval_script("src = null; sep = null; 0")
            .expect("drop strings");
        {
            let vm = &mut engine.realm_mut().vm;
            vm.collect_young(&mut DefaultHost);
        }
        engine
            .eval_script("src = 'xx' + '++yy++zz'; sep = '+' + '+'; 0")
            .expect("new strings");
        assert_eq!(
            engine
                .eval_script("var r1 = src.split(sep); r1.join('|')")
                .expect("split reused ids"),
            "xx|yy|zz"
        );
        if !cfg!(feature = "gc_zeal") {
            let vm = &mut engine.realm_mut().vm;
            let r1 = global_object(vm, "r1");
            let header = vm.heap.header(r1);
            assert_eq!(header.flags & FLAG_SHARED_ELEMENTS, 0);
        }
        engine
            .eval_script("src = null; sep = null; 0")
            .expect("drop strings again");
        {
            let vm = &mut engine.realm_mut().vm;
            vm.collect_young(&mut DefaultHost);
        }
        engine
            .eval_script("src = 'mm' + '==nn'; sep = '=' + '='; 0")
            .expect("new strings again");
        assert_eq!(
            engine
                .eval_script("var r2 = src.split(sep); r2.join('|')")
                .expect("split reused ids again"),
            "mm|nn"
        );
        if !cfg!(feature = "gc_zeal") {
            let vm = &mut engine.realm_mut().vm;
            let r2 = global_object(vm, "r2");
            let header = vm.heap.header(r2);
            assert_eq!(header.flags & FLAG_SHARED_ELEMENTS, 0);
        }
        engine
            .eval_script("var d = { a: 1, b: 2, c: 3 }; delete d.a; d.d = 4; 0")
            .expect("dict");
        assert_eq!(
            engine
                .eval_script("Object.keys(d).join(',')")
                .expect("dict keys"),
            "b,c,d"
        );
        collect_all_and_check(&mut engine);
        assert_eq!(
            engine
                .eval_script("Object.keys(d).join(',')")
                .expect("dict keys after gc"),
            "b,c,d"
        );
        engine
            .eval_script("delete d.b; d.e = 5; 0")
            .expect("mutate dict");
        assert_eq!(
            engine
                .eval_script("Object.keys(d).join(',')")
                .expect("dict keys mutated"),
            "c,d,e"
        );
    }

    #[test]
    fn large_and_oneshot_splits_stay_unshared() {
        let mut engine = Engine::new().expect("engine");
        assert_eq!(
            engine
                .eval_script(
                    "var first = 'u,v,w'.split(','); var big = 'a,'.repeat(80); \
                     big.split(','); big.split(','); var b3 = big.split(','); b3.length",
                )
                .expect("split"),
            "81"
        );
        let (first, b3) = {
            let vm = &mut engine.realm_mut().vm;
            (global_object(vm, "first"), global_object(vm, "b3"))
        };
        {
            let vm = &mut engine.realm_mut().vm;
            for id in [first, b3] {
                let header = vm.heap.header(id);
                assert_eq!(header.flags & FLAG_SHARED_ELEMENTS, 0);
                assert_eq!(header.payload, 0);
            }
            let fresh =
                crate::vm::new_array(vm, ElementsKind::PackedValues(vec![Value::UNDEFINED]));
            let fresh = fresh.as_object().expect("fresh array");
            let fresh_header = vm.heap.header(fresh);
            for id in [first, b3] {
                let header = vm.heap.header(id);
                assert_eq!(header.flags, fresh_header.flags);
                assert_eq!(header.shape, fresh_header.shape);
                assert_eq!(header.proto, fresh_header.proto);
                assert_eq!(header.payload, fresh_header.payload);
                assert_eq!(header.kind, fresh_header.kind);
                assert_eq!(header.inline_cap, fresh_header.inline_cap);
                assert_eq!(header.aux, fresh_header.aux);
                assert_eq!(header.aux_u32, fresh_header.aux_u32);
                assert_eq!(header.is_extensible(), fresh_header.is_extensible());
                assert_eq!(header.elements.is_some(), fresh_header.elements.is_some());
                assert_eq!(
                    vm.heap.class_of_granule(id.raw()),
                    vm.heap.class_of_granule(fresh.raw())
                );
            }
        }
        assert_eq!(
            engine
                .eval_script(
                    "[Array.isArray(first), Object.isExtensible(first), \
                      (first.push('x'), first.length), (first.length = 0, first.length), \
                      Array.isArray(b3), Object.isExtensible(b3)].join(',')",
                )
                .expect("ordinary array behavior"),
            "true,true,4,0,true,true"
        );
    }

    #[test]
    fn const_array_literals_share_after_first_hit_and_unshare_on_mutation() {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1 << 60);
        engine
            .eval_script(
                "function mkI() { return [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]; }\n\
                 function mkF() { return [1, 2.5, -0, 4]; }\n\
                 function mkV() { return [null, true, false, void 0]; }\n\
                 var i0 = mkI(), i1 = mkI(), i2 = mkI();\n\
                 var f0 = mkF(), f1 = mkF(), f2 = mkF();\n\
                 var v0 = mkV(), v1 = mkV(), v2 = mkV();\n\
                 0",
            )
            .expect("setup");
        let (i0, i1, i2, f0, f1, f2, v0, v1, v2) = {
            let vm = &mut engine.realm_mut().vm;
            (
                global_object(vm, "i0"),
                global_object(vm, "i1"),
                global_object(vm, "i2"),
                global_object(vm, "f0"),
                global_object(vm, "f1"),
                global_object(vm, "f2"),
                global_object(vm, "v0"),
                global_object(vm, "v1"),
                global_object(vm, "v2"),
            )
        };
        {
            let vm = &engine.realm().vm;
            for id in [i0, f0, v0] {
                let header = vm.heap.header(id);
                assert_eq!(header.flags & FLAG_SHARED_ELEMENTS, 0);
            }
            if !cfg!(feature = "gc_zeal") {
                for (left, right) in [(i1, i2), (f1, f2), (v1, v2)] {
                    assert_ne!(left, right);
                    let left_header = vm.heap.header(left);
                    let right_header = vm.heap.header(right);
                    assert_ne!(left_header.flags & FLAG_SHARED_ELEMENTS, 0);
                    assert_ne!(right_header.flags & FLAG_SHARED_ELEMENTS, 0);
                    assert_eq!(left_header.elements, right_header.elements);
                    assert_eq!(left_header.payload, right_header.payload);
                    assert_ne!(left_header.payload, 0);
                }
            }
        }
        let result = engine
            .eval_script(
                "var i3 = mkI();\n\
                 i3.tag = { n: 42 };\n\
                 i1[0] = 99;\n\
                 i1.push(10);\n\
                 f1.reverse();\n\
                 f1.length = 2;\n\
                 delete v1[1];\n\
                 v1.fill(7, 2, 4);\n\
                 [\n\
                   i1.join(','), i2.join(','), mkI().join(','),\n\
                   f1.join(','), f2[0], f2[1], Object.is(f2[2], -0), f2.length,\n\
                   (1 in v1), v1[2], (1 in v2), v2[1], v2[2], v2[3] === undefined,\n\
                   i3.tag.n, i3[9]\n\
                 ].join('|')",
            )
            .expect("mutations");
        assert_eq!(
            result,
            "99,1,2,3,4,5,6,7,8,9,10|0,1,2,3,4,5,6,7,8,9|0,1,2,3,4,5,6,7,8,9|\
             4,0|1|2.5|true|4|false|7|true|true|false|true|42|9"
        );
        {
            let vm = &engine.realm().vm;
            let i1_header = vm.heap.header(i1);
            let f1_header = vm.heap.header(f1);
            let v1_header = vm.heap.header(v1);
            let i2_elems = vm.heap.header(i2).elements;
            let f2_elems = vm.heap.header(f2).elements;
            let v2_elems = vm.heap.header(v2).elements;
            for (header, other) in [
                (&i1_header, i2_elems),
                (&f1_header, f2_elems),
                (&v1_header, v2_elems),
            ] {
                assert_eq!(header.flags & FLAG_SHARED_ELEMENTS, 0);
                assert_eq!(header.payload, 0);
                assert_ne!(header.elements, other);
            }
        }
        collect_all_and_check(&mut engine);
        assert_eq!(
            engine
                .eval_script(
                    "[i2.join(','), f2[1], Object.is(f2[2], -0), v2[1], i3.tag.n, \
                      i3[9]].join('|')",
                )
                .expect("survivors"),
            "0,1,2,3,4,5,6,7,8,9|2.5|true|true|42|9"
        );
        engine
            .eval_script("var post0 = mkI(), post1 = mkI(), post2 = mkI(); 0")
            .expect("post gc");
        let (post0, post1, post2) = {
            let vm = &mut engine.realm_mut().vm;
            (
                global_object(vm, "post0"),
                global_object(vm, "post1"),
                global_object(vm, "post2"),
            )
        };
        {
            let vm = &engine.realm().vm;
            let post0_header = vm.heap.header(post0);
            assert_eq!(post0_header.flags & FLAG_SHARED_ELEMENTS, 0);
            if !cfg!(feature = "gc_zeal") {
                let post1_header = vm.heap.header(post1);
                let post2_header = vm.heap.header(post2);
                assert_ne!(post1_header.flags & FLAG_SHARED_ELEMENTS, 0);
                assert_ne!(post2_header.flags & FLAG_SHARED_ELEMENTS, 0);
                assert_eq!(post1_header.elements, post2_header.elements);
                assert_eq!(post1_header.payload, post2_header.payload);
                assert_ne!(post1_header.payload, 0);
            }
        }
        engine
            .eval_script(
                "i0 = i1 = i2 = i3 = f0 = f1 = f2 = v0 = v1 = v2 = \
                 post0 = post1 = post2 = null; 0",
            )
            .expect("drop");
        collect_all_and_check(&mut engine);
    }

    #[test]
    fn large_const_array_stays_unshared_and_low_fuel_exhausts() {
        let mut engine = Engine::new().expect("engine");
        let items = (0..65)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let source = format!(
            "function mkBig() {{ return [{items}]; }} \
             var b0 = mkBig(), b1 = mkBig(), b2 = mkBig(); b2[64]"
        );
        assert_eq!(engine.eval_script(&source).expect("big literal"), "64");
        let (b1, b2) = {
            let vm = &mut engine.realm_mut().vm;
            (global_object(vm, "b1"), global_object(vm, "b2"))
        };
        {
            let vm = &engine.realm().vm;
            let b1_header = vm.heap.header(b1);
            let b2_header = vm.heap.header(b2);
            assert_eq!(b1_header.flags & FLAG_SHARED_ELEMENTS, 0);
            assert_eq!(b2_header.flags & FLAG_SHARED_ELEMENTS, 0);
            assert_ne!(b1_header.elements, b2_header.elements);
        }
        engine.realm_mut().vm.reset_fuel(20);
        let error = engine
            .eval_script("while (true) { var a = [1, 2, 3, 4]; }")
            .expect_err("low fuel");
        assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(engine.realm().vm.fuel, 0);
    }

    #[test]
    fn same_element_value_distinguishes_signed_zero_and_matches_equal_numbers() {
        use crate::heap::Heap;

        assert!(Heap::same_element_value(
            Value::from_i32(1),
            Value::from_i32(1)
        ));
        assert!(Heap::same_element_value(
            Value::from_i32(1),
            Value::from_f64(1.0)
        ));
        assert!(Heap::same_element_value(
            Value::from_f64(1.0),
            Value::from_i32(1)
        ));
        assert!(Heap::same_element_value(
            Value::from_i32(0),
            Value::from_f64(0.0)
        ));
        assert!(Heap::same_element_value(
            Value::from_f64(0.0),
            Value::from_i32(0)
        ));
        assert!(!Heap::same_element_value(
            Value::from_i32(0),
            Value::from_f64(-0.0)
        ));
        assert!(!Heap::same_element_value(
            Value::from_f64(-0.0),
            Value::from_i32(0)
        ));
        assert!(Heap::same_element_value(
            Value::from_f64(-0.0),
            Value::from_f64(-0.0)
        ));
        assert!(Heap::same_element_value(
            Value::from_f64(f64::NAN),
            Value::from_f64(f64::NAN)
        ));
        assert!(!Heap::same_element_value(Value::from_i32(0), Value::FALSE));
        assert!(!Heap::same_element_value(Value::from_i32(0), Value::NULL));
        assert!(!Heap::same_element_value(
            Value::from_i32(1),
            Value::from_f64(1.5)
        ));
        assert!(Heap::same_element_value(Value::TRUE, Value::TRUE));
        assert!(Heap::same_element_value(Value::UNDEFINED, Value::UNDEFINED));
    }

    #[test]
    fn noop_writes_keep_shared_elements_and_edge_cases_match_js() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "function mkI() { return [1, 0, 0, 0, 1, 0, 0, 0, 1]; }\n\
                 function mkF() { return [1, 2.5, -0, 4]; }\n\
                 function mkV() { return [null, true, false, void 0]; }\n\
                 var i0 = mkI(), i1 = mkI(), i2 = mkI(), iNeg = mkI();\n\
                 var iSealed = mkI(), iFrozen = mkI(), iProto = mkI();\n\
                 var f0 = mkF(), f1 = mkF(), f2 = mkF(), fZero = mkF();\n\
                 var v0 = mkV(), v1 = mkV(), v2 = mkV();\n\
                 0",
            )
            .expect("setup");
        let result = engine
            .eval_script(
                "(function () {\n\
                   'use strict';\n\
                   var out = [];\n\
                   var fsrc = [1.5, 1.0, 0.0];\n\
                   fsrc[0] = 1.0;\n\
                   for (var k = 0; k < 9; k++) i1[k] = i2[k];\n\
                   i1[0] = fsrc[0];\n\
                   i1[1] = fsrc[2];\n\
                   i1['0'] = 1;\n\
                   Reflect.set(i1, 4, 1);\n\
                   iNeg[1] = -0;\n\
                   out.push(Object.is(iNeg[1], -0), Object.is(i2[1], 0));\n\
                   f1[0] = 1; f1[1] = 2.5; f1[2] = -0; f1[3] = 4;\n\
                   fZero[2] = 0;\n\
                   out.push(\n\
                     Object.is(f1[2], -0), f1[3],\n\
                     Object.is(fZero[2], 0), Object.is(f2[2], -0)\n\
                   );\n\
                   v1[0] = null; v1[1] = true; v1[2] = false; v1[3] = undefined;\n\
                   Object.freeze(iFrozen);\n\
                   try { iFrozen[0] = 1; out.push('no-throw'); } catch (e) { out.push(e.name); }\n\
                   Object.seal(iSealed);\n\
                   iSealed[0] = 1;\n\
                   try { iSealed[9] = 2; out.push('no-throw'); } catch (e) { out.push(e.name); }\n\
                   globalThis.protoChild = Object.create(iProto);\n\
                   iProto[0] = 1;\n\
                   out.push(globalThis.protoChild[0]);\n\
                   var log = '';\n\
                   Object.defineProperty(Array.prototype, 0, {\n\
                     set(v) { log += 's0:' + v; }, configurable: true\n\
                   });\n\
                   Object.defineProperty(Array.prototype, 9, {\n\
                     set(v) { log += 's9:' + v; }, configurable: true\n\
                   });\n\
                   i1[0] = 1;\n\
                   i2[9] = 7;\n\
                   delete Array.prototype[0];\n\
                   delete Array.prototype[9];\n\
                   out.push(log, i1.length, i2.length);\n\
                   return out.join('|');\n\
                 })()",
            )
            .expect("writes");
        assert_eq!(
            result,
            "true|true|true|4|true|true|TypeError|TypeError|1|s9:7|9|9"
        );
        let (i1, i2, i_neg, i_sealed, i_frozen, i_proto, f1, f2, f_zero, v1, v2) = {
            let vm = &mut engine.realm_mut().vm;
            (
                global_object(vm, "i1"),
                global_object(vm, "i2"),
                global_object(vm, "iNeg"),
                global_object(vm, "iSealed"),
                global_object(vm, "iFrozen"),
                global_object(vm, "iProto"),
                global_object(vm, "f1"),
                global_object(vm, "f2"),
                global_object(vm, "fZero"),
                global_object(vm, "v1"),
                global_object(vm, "v2"),
            )
        };
        if !cfg!(feature = "gc_zeal") {
            let vm = &engine.realm().vm;
            let i2_elems = vm.heap.header(i2).elements;
            for id in [i1, i2, i_sealed, i_frozen, i_proto] {
                let header = vm.heap.header(id);
                assert_ne!(header.flags & FLAG_SHARED_ELEMENTS, 0);
                assert_eq!(header.elements, i2_elems);
            }
            assert_eq!(vm.heap.header(i_neg).flags & FLAG_SHARED_ELEMENTS, 0);
            assert_ne!(vm.heap.header(i_neg).elements, i2_elems);
            let f2_elems = vm.heap.header(f2).elements;
            assert_ne!(vm.heap.header(f1).flags & FLAG_SHARED_ELEMENTS, 0);
            assert_eq!(vm.heap.header(f1).elements, f2_elems);
            assert_eq!(vm.heap.header(f_zero).flags & FLAG_SHARED_ELEMENTS, 0);
            assert_ne!(vm.heap.header(f_zero).elements, f2_elems);
            assert_ne!(vm.heap.header(v1).flags & FLAG_SHARED_ELEMENTS, 0);
            assert_eq!(vm.heap.header(v1).elements, vm.heap.header(v2).elements);
        }
        assert_eq!(
            engine
                .eval_script("iProto[0] = 42; protoChild[0] + '|' + i2[0]")
                .expect("proto mutate"),
            "42|1"
        );
        {
            let vm = &engine.realm().vm;
            assert_eq!(vm.heap.header(i_proto).flags & FLAG_SHARED_ELEMENTS, 0);
            assert_ne!(
                vm.heap.header(i_proto).elements,
                vm.heap.header(i2).elements
            );
        }
        engine
            .eval_script(
                "i0 = i1 = i2 = iNeg = iSealed = iFrozen = iProto = protoChild = \
                 f0 = f1 = f2 = fZero = v0 = v1 = v2 = null; 0",
            )
            .expect("drop");
        collect_all_and_check(&mut engine);
    }
}
