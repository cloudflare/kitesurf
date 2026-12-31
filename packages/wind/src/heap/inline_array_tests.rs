// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::heap::{ElementsKind, FLAG_INLINE_ELEMENTS, Heap, ObjectKind, SlabClass};
use crate::value::ObjectId;
use crate::{DefaultHost, Engine};

fn object_id(engine: &mut Engine, source: &str) -> ObjectId {
    let script = format!("var __inline_value = {source}; __inline_value");
    let value = engine.eval_value(&script).expect(source);
    value.as_object().expect(source)
}

fn assert_inline_array(heap: &Heap, id: ObjectId, len: u32, cap: u8, class: SlabClass) {
    let header = heap.header(id);
    assert_eq!(header.kind, ObjectKind::Array);
    assert_eq!(header.elements, None);
    assert_ne!(header.flags & FLAG_INLINE_ELEMENTS, 0);
    assert_eq!(header.aux_u32, len);
    assert_eq!(header.inline_cap, cap);
    assert_eq!(heap.class_of_granule(id.raw()), Some(class));
}

fn array_element(heap: &Heap, id: ObjectId, index: u32) -> crate::value::Value {
    let header = heap.header(id);
    if header.kind == ObjectKind::Array && header.flags & FLAG_INLINE_ELEMENTS != 0 {
        return heap.inline_value(id, index as u8);
    }
    let elements = header.elements.expect("elements");
    heap.elements.get_elem(elements, index).expect("element")
}

#[test]
fn inline_array_lengths_0_to_5_layout_and_move_out() {
    let mut engine = Engine::new().expect("engine");
    let id = object_id(&mut engine, "[]");
    let header = engine.realm().vm.heap.header(id);
    assert_eq!(header.kind, ObjectKind::Array);
    assert_eq!(header.elements, None);
    assert_eq!(header.flags & FLAG_INLINE_ELEMENTS, 0);
    assert_eq!(header.aux_u32, 0);
    assert_eq!(header.inline_cap, 0);
    assert_eq!(
        engine.realm().vm.heap.class_of_granule(id.raw()),
        Some(SlabClass::Class0)
    );
    let id = object_id(&mut engine, "[1]");
    let heap = &engine.realm().vm.heap;
    let header = heap.header(id);
    assert_eq!(header.kind, ObjectKind::Array);
    assert_eq!(header.flags & FLAG_INLINE_ELEMENTS, 0);
    assert_eq!(header.inline_cap, 0);
    assert_eq!(header.aux_u32, 0);
    assert_eq!(heap.class_of_granule(id.raw()), Some(SlabClass::Class0));
    let elements = heap.elements_of(id).expect("[1]");
    assert!(matches!(
        heap.elements.get(elements),
        Some(ElementsKind::InlineI32 {
            len: 1,
            data: [1, 0, 0]
        })
    ));
    for (source, len, cap, class) in [
        ("[1, 2]", 2u32, 2u8, SlabClass::Class1),
        ("[1, 2, 3]", 3, 4, SlabClass::Class2),
        ("((v) => [1, 2, 3, v])(4)", 4, 4, SlabClass::Class2),
    ] {
        let id = object_id(&mut engine, source);
        assert_inline_array(&engine.realm().vm.heap, id, len, cap, class);
        for i in 0..len {
            let value = engine.realm().vm.heap.inline_value(id, i as u8);
            assert_eq!(value.as_i32(), Some((i + 1) as i32), "{source}");
        }
        if len < u32::from(cap) {
            assert!(
                engine
                    .realm()
                    .vm
                    .heap
                    .inline_value(id, len as u8)
                    .is_empty(),
                "{source}"
            );
        }
        let elements = engine
            .realm_mut()
            .vm
            .heap
            .own_elements(id)
            .expect("materialize");
        let heap = &engine.realm().vm.heap;
        let header = heap.header(id);
        assert_eq!(header.elements, Some(elements), "{source}");
        assert_eq!(header.flags & FLAG_INLINE_ELEMENTS, 0, "{source}");
        assert_eq!(header.aux_u32, 0, "{source}");
        for slot in 0..cap {
            assert!(heap.inline_value(id, slot).is_undefined(), "{source}");
        }
    }
    let id = object_id(&mut engine, "[1, 2, 3, 4, 5]");
    let header = engine.realm().vm.heap.header(id);
    assert_eq!(header.kind, ObjectKind::Array);
    assert!(header.elements.is_some());
    assert_eq!(header.flags & FLAG_INLINE_ELEMENTS, 0);
    assert_eq!(header.aux_u32, 0);
    assert_eq!(
        engine.realm().vm.heap.class_of_granule(id.raw()),
        Some(SlabClass::Class0)
    );
    for keys in 1..=5u32 {
        let object = (1..=keys)
            .map(|i| format!("k{i}: {i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let source = format!("Object.entries({{{object}}})");
        let id = object_id(&mut engine, &source);
        if keys <= 4 {
            let (cap, class) = if keys <= 2 {
                (2, SlabClass::Class1)
            } else {
                (4, SlabClass::Class2)
            };
            assert_inline_array(&engine.realm().vm.heap, id, keys, cap, class);
        } else {
            let heap = &engine.realm().vm.heap;
            let header = heap.header(id);
            assert_eq!(header.kind, ObjectKind::Array);
            assert!(header.elements.is_some());
            assert_eq!(header.flags & FLAG_INLINE_ELEMENTS, 0);
            assert_eq!(header.aux_u32, 0);
        }
        for index in 0..keys {
            let pair = array_element(&engine.realm().vm.heap, id, index);
            let pair_id = pair.as_object().expect("pair");
            let heap = &engine.realm().vm.heap;
            assert_inline_array(heap, pair_id, 2, 2, SlabClass::Class1);
            assert!(!heap.inline_value(pair_id, 0).is_empty());
            assert_eq!(
                heap.inline_value(pair_id, 1).as_i32(),
                Some(index as i32 + 1)
            );
        }
    }
    engine
        .eval_script(
            "var m = new Map([['a', 1], ['b', 2], ['c', 3]]); \
             var it = m.entries(); \
             var p0 = it.next().value; \
             var p1 = it.next().value; \
             var p2 = it.next().value; 0",
        )
        .expect("map pairs");
    for name in ["p0", "p1", "p2"] {
        let id = object_id(&mut engine, name);
        let heap = &engine.realm().vm.heap;
        assert_inline_array(heap, id, 2, 2, SlabClass::Class1);
        assert!(!heap.inline_value(id, 0).is_empty());
        assert!(!heap.inline_value(id, 1).is_empty());
    }
    let error = engine
        .eval_script(concat!(
            "var deep = [1]; for (var i = 0; i < 600; i++) ",
            "deep = [deep]; JSON.stringify(deep)"
        ))
        .expect_err("deep nested inline arrays");
    assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
}

#[test]
fn all_array_operations_lengths_0_to_5_before_and_after_move_out() {
    let mut engine = Engine::new().expect("engine");
    let script = r#"
function snap(x) {
  const parts = ['len=' + x.length];
  for (let i = 0; i < x.length; i++) {
    parts.push(i in x ? 'i' + i + '=' + String(x[i]) : 'h' + i);
  }
  const names = Object.getOwnPropertyNames(x);
  parts.push('names=' + names.join(','));
  const props = [];
  for (const k of names) {
    if (k === 'length') continue;
    const d = Object.getOwnPropertyDescriptor(x, k);
    props.push(k + ':' + (d && 'value' in d ? String(d.value) : '?'));
  }
  parts.push('props=' + props.join(','));
  parts.push('json=' + JSON.stringify(x));
  return parts.join('|');
}
const make = [
  () => [],
  () => [1],
  () => [1, 2],
  () => [1, 2, 3],
  () => [1, 2, 3, 4],
  () => [1, 2, 3, 4, 5]
];
function moved(x) {
  const y = x.slice();
  y.push(999);
  y.pop();
  return y;
}
const ops = [
  x => x.length,
  x => x[1],
  x => x.at(-1),
  x => x.slice().join(','),
  x => x.concat([7, 8]).join(','),
  x => x.join('|'),
  x => x.indexOf(2),
  x => x.lastIndexOf(2),
  x => x.includes(2),
  x => x.flat().join(','),
  x => { let s = ''; x.forEach((v, i) => s += i + ':' + v + ';'); return s; },
  x => x.map(v => v * 2).join(','),
  x => x.filter(v => v % 2 === 0).join(','),
  x => x.reduce((s, v) => s + v, 0),
  x => x.reduceRight((s, v) => s + v, 0),
  x => x.find(v => v > 1),
  x => x.findIndex(v => v > 1),
  x => x.some(v => v > 1),
  x => x.every(v => v > 0),
  x => { let s = ''; for (const v of x) s += v + ','; return s; },
  x => { let s = ''; for (const k in x) s += k + ','; return s; },
  x => { const [a, b, c, d] = x; return [a, b, c, d].join(','); },
  x => [...x].join(','),
  x => (function () { return Array.prototype.join.call(arguments, ','); }).apply(null, x),
  x => Object.keys(x).join(','),
  x => Object.values(x).join(','),
  x => Object.entries(x).map(e => e.join(':')).join(','),
  x => JSON.stringify(Object.fromEntries(Object.entries(x))),
  x => Reflect.ownKeys(x).join(','),
  x => Object.getOwnPropertyNames(x).join(','),
  x => JSON.stringify(x),
  x => JSON.stringify(x, ['0', '1']),
  x => x.hasOwnProperty(1),
  x => Object.prototype.hasOwnProperty.call(x, 1),
  x => x[1] = 9,
  x => { x.push(9); return x.join(','); },
  x => { x.pop(); return x.join(','); },
  x => { x.shift(); return x.join(','); },
  x => { x.unshift(9); return x.join(','); },
  x => { x.splice(1, 1, 7, 8); return x.join(','); },
  x => { x.sort((a, b) => a - b); return x.join(','); },
  x => { x.reverse(); return x.join(','); },
  x => { x.fill(5); return x.join(','); },
  x => { x.copyWithin(0, 1); return x.join(','); },
  x => { delete x[1]; return x.length + ':' + Object.keys(x).join(','); },
  x => { x.length = 2; return x.length + ':' + x.join(','); },
  x => { x.length = 6; return x.length + ':' + x.join(','); },
  x => { x.p = 3; return x.p + ':' + x.length; },
  x => { delete x.p; return String(x.p); },
  x => { x['k'] = 4; return x.k; },
  x => { x[1] = 2.5; return x.join(','); },
  x => { x[1] = 's'; return x.join(','); }
];
for (let n = 0; n <= 5; n++) {
  for (let i = 0; i < ops.length; i++) {
    const a = make[n]();
    const b = moved(make[n]());
    const sa0 = snap(a), sb0 = snap(b);
    if (sa0 !== sb0) throw new Error('initial ' + n + ':' + sa0 + ' vs ' + sb0);
    const ra = ops[i](a);
    const rb = ops[i](b);
    const sa = snap(a), sb = snap(b);
    if (String(ra) !== String(rb) || sa !== sb) {
      throw new Error('op ' + n + '/' + i + ': ' + String(ra) + ' vs ' +
        String(rb) + ' snap ' + sa + ' vs ' + sb);
    }
  }
}
'ok'
"#;
    assert_eq!(engine.eval_script(script).expect("array ops"), "ok");
    let literals = [
        "[]",
        "[1]",
        "[1, 2]",
        "[1, 2, 3]",
        "[1, 2, 3, 4]",
        "[1, 2, 3, 4, 5]",
    ];
    for (n, literal) in literals.iter().enumerate() {
        let expected = (1..=n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let setup = format!(
            "var pa = {literal}; var pb = pa.slice(); pb.push(999); pb.pop(); \
             var pout = 'unset'; var pout2 = 'unset2'; \
             Promise.all(pa).then(v => pout = v.join(',')); \
             Promise.all(pb).then(v => pout2 = v.join(',')); 0"
        );
        engine.eval_script(&setup).expect("promise setup");
        let result = engine
            .eval_script("pout + '|' + pout2")
            .expect("promise result");
        assert_eq!(result, format!("{expected}|{expected}"), "promise {n}");
    }
}

#[test]
fn inline_array_holes_and_prototype_indices() {
    let mut engine = Engine::new().expect("engine");
    let script = r#"
function check(cond, msg) { if (!cond) throw new Error(msg); }
let h0 = [,];
check(h0.length === 1, 'h0 len');
check(!(0 in h0), 'h0 hole');
check(h0[0] === undefined, 'h0 read');
check(Object.keys(h0).join(',') === '', 'h0 keys');
check(JSON.stringify(h0) === '[null]', 'h0 json');
let h1 = [, 1];
check(h1.length === 2 && !(0 in h1) && 1 in h1, 'h1 holes');
check(Object.keys(h1).join(',') === '1', 'h1 keys');
let h2 = [1, , 3];
check(h2.length === 3 && 0 in h2 && !(1 in h2) && 2 in h2, 'h2 holes');
check(h2.join(',') === '1,,3', 'h2 join');
let h3 = [,,, 4];
check(h3.length === 4 && !(0 in h3) && !(1 in h3) && !(2 in h3) && 3 in h3, 'h3 holes');
check(h3.join(',') === ',,,4', 'h3 join');
let named = [1, , 3];
named.x = 4;
check(Object.keys(named).join(',') === '0,2,x', 'named keys');
Array.prototype[1] = 99;
try {
  const p = [10, , 30];
  check(p[1] === 99, 'proto read');
  check(1 in p, 'proto in');
  check(Object.keys(p).join(',') === '0,2', 'proto keys');
  let seen = '';
  for (const k in p) seen += k + ',';
  check(seen === '0,2,1,', 'proto forin ' + seen);
  check(p.map(v => String(v)).join('|') === '10|99|30', 'proto map');
  check(p.join('|') === '10|99|30', 'proto join');
  check(p.indexOf(99) === 1, 'proto indexOf');
} finally {
  delete Array.prototype[1];
}
let setterSeen = [];
Object.defineProperty(Array.prototype, '1', {
  set(v) { setterSeen.push(v); },
  configurable: true
});
try {
  const s = [10, , 30];
  s[1] = 42;
  check(setterSeen.join(',') === '42', 'proto setter ' + setterSeen.join(','));
  check(!s.hasOwnProperty(1), 'proto setter own');
  check(s.length === 3, 'proto setter len');
  check(Object.keys(s).join(',') === '0,2', 'proto setter keys');
} finally {
  delete Array.prototype[1];
}
const proto = [10, 20];
const o = Object.create(proto);
check(o[0] === 10 && o[1] === 20, 'proto array read');
check(0 in o && 1 in o, 'proto array in');
check(Object.keys(o).join(',') === '', 'proto array own keys');
let keys = '';
for (const k in o) keys += k + ',';
check(keys === '0,1,', 'proto array forin ' + keys);
'ok'
"#;
    assert_eq!(engine.eval_script(script).expect("holes"), "ok");
}

#[test]
fn inline_array_frozen_sealed_named_props_private_and_subclass() {
    let mut engine = Engine::new().expect("engine");
    let script = r#"
function check(cond, msg) { if (!cond) throw new Error(msg); }
let a = [1, 2, 3];
check(Object.isFrozen(Object.freeze(a)) && a.length === 3 && a[0] === 1, 'freeze');
let threw = false;
try { a.push(4); } catch (e) { threw = e instanceof TypeError; }
check(threw && a.length === 3, 'frozen push');
let b = [1, 2];
Object.seal(b);
b[0] = 5;
check(b[0] === 5 && b.length === 2, 'seal write');
threw = false;
try { b.push(3); } catch (e) { threw = e instanceof TypeError; }
check(threw && b.length === 2, 'seal push');
let c = [1, 2];
c.x = 7;
c['y'] = 8;
check(c.x === 7 && c.y === 8 && c.length === 2, 'named add');
Object.defineProperty(c, 'z', {
  value: 9, enumerable: true, writable: true, configurable: true
});
check(c.z === 9, 'define');
let g = 0;
Object.defineProperty(c, 'acc', {
  get() { return g; }, set(v) { g = v; }, enumerable: true, configurable: true
});
c.acc = 11;
check(c.acc === 11, 'accessor');
Object.defineProperties(c, {
  p: { value: 1, enumerable: true },
  q: { value: 2, enumerable: true }
});
check(c.p === 1 && c.q === 2, 'defineProperties');
let d = [1, 2];
Object.assign(d, { m: 3, n: 4 });
check(d.m === 3 && d.n === 4 && d.length === 2, 'assign');
let e = [1, 2];
Object.preventExtensions(e);
threw = false;
try { e.push(3); } catch (err) { threw = err instanceof TypeError; }
check(threw && e.length === 2, 'preventExtensions');
let f = [1, 2, 3];
f.length = 1;
check(f.length === 1 && f[0] === 1, 'len shrink');
let idx = [1, 2];
Object.defineProperty(idx, '0', {
  value: 9, writable: true, enumerable: true, configurable: true
});
check(idx[0] === 9 && idx.length === 2, 'define index');
Object.defineProperty(idx, '2', {
  value: 3, writable: true, enumerable: true, configurable: true
});
check(idx.length === 3 && idx[2] === 3, 'define append');
let dict = [1, 2];
for (let i = 0; i < 20; i++) dict['k' + i] = i;
dict[0] = 7;
check(dict[0] === 7 && dict.k19 === 19 && dict.length === 2, 'dict');
class Sub extends Array {
  #x = 5;
  #m() { return this.#x + this.length; }
  get value() { return this.#m(); }
  static make(...items) { return new Sub(...items); }
}
const s = Sub.make(1, 2, 3);
check(s instanceof Sub && s.length === 3 && s[2] === 3, 'subclass');
check(s.value === 8, 'subclass private');
s.push(4);
check(s.value === 9, 'subclass private after push');
const t = s.slice(0, 2);
check(t instanceof Sub && t.value === 7, 'subclass slice');
const u = s.map(v => v * 2);
check(u instanceof Sub && u.value === 9, 'subclass map');
'ok'
"#;
    assert_eq!(engine.eval_script(script).expect("frozen"), "ok");
}

#[test]
fn inline_array_proxy_and_reflect() {
    let mut engine = Engine::new().expect("engine");
    let script = r#"
function check(cond, msg) { if (!cond) throw new Error(msg); }
function run(arr, label) {
  const log = [];
  const proxy = new Proxy(arr, {
    get(t, k, r) { log.push('get:' + String(k)); return Reflect.get(t, k, r); },
    set(t, k, v, r) { log.push('set:' + String(k)); return Reflect.set(t, k, v, r); },
    has(t, k) { log.push('has:' + String(k)); return Reflect.has(t, k); },
    deleteProperty(t, k) {
      log.push('del:' + String(k));
      return Reflect.deleteProperty(t, k);
    },
    ownKeys(t) { log.push('keys'); return Reflect.ownKeys(t); },
    getOwnPropertyDescriptor(t, k) {
      log.push('desc:' + String(k));
      return Reflect.getOwnPropertyDescriptor(t, k);
    }
  });
  check(Array.isArray(proxy), label + ' isArray');
  check(proxy.length === arr.length, label + ' length');
  check(Reflect.get(proxy, '0') === arr[0], label + ' get0');
  check(Reflect.has(proxy, '1') === (1 in arr), label + ' has1');
  check(Reflect.set(proxy, '1', 42) === true, label + ' set1');
  check(proxy[1] === 42, label + ' read1');
  check(Reflect.deleteProperty(proxy, '0') === true, label + ' del0');
  check(proxy.slice().join(',') === arr.slice().join(','), label + ' slice');
  check(proxy.concat([9]).join(',') === arr.concat([9]).join(','), label + ' concat');
  check(proxy.indexOf(42) === arr.indexOf(42), label + ' indexOf');
  check(Reflect.ownKeys(proxy).join(',') === Reflect.ownKeys(arr).join(','),
    label + ' ownKeys');
  check(log.length > 0, label + ' log');
}
const make = [
  () => [],
  () => [1],
  () => [1, 2],
  () => [1, 2, 3],
  () => [1, 2, 3, 4],
  () => [1, 2, 3, 4, 5]
];
for (let n = 0; n <= 5; n++) {
  const a = make[n]();
  const b = make[n]();
  b.push(999);
  b.pop();
  run(a, 'inline' + n);
  run(b, 'moved' + n);
}
'ok'
"#;
    assert_eq!(engine.eval_script(script).expect("proxy"), "ok");
}

#[test]
fn inline_array_gc_write_barriers_collection_during_move_and_vm_clone() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var old = [1, 2]; var frozen = [1, 2, 3]; 0")
        .expect("setup");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    for name in ["old", "frozen"] {
        let id = object_id(&mut engine, name);
        let heap = &engine.realm().vm.heap;
        let header = heap.header(id);
        assert_eq!(header.kind, ObjectKind::Array);
        assert_eq!(header.elements, None);
        assert_ne!(header.flags & FLAG_INLINE_ELEMENTS, 0, "{name}");
    }
    engine
        .eval_script("old[0] = { v: 11 }; old.x = { v: 12 }; old[1] = { v: 13 }; 0")
        .expect("write young");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("old[0].v + ':' + old[1].v + ':' + old.x.v")
            .expect("read young"),
        "11:13:12"
    );
    engine
        .eval_script("var f2 = [1, 2]; var f3 = [{ v: 31 }, { v: 32 }]; 0")
        .expect("setup frozen");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let f2 = object_id(&mut engine, "f2");
    assert_inline_array(&engine.realm().vm.heap, f2, 2, 2, SlabClass::Class1);
    engine
        .eval_script("f2[0] = { v: 21 }; Object.freeze(f2); Object.freeze(f3); 0")
        .expect("freeze young");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("f2[0].v + ':' + f3[0].v + ':' + f3[1].v")
            .expect("read frozen"),
        "21:31:32"
    );
    engine
        .eval_script("var held = [{ v: 41 }, { v: 42 }, { v: 43 }]; 0")
        .expect("held setup");
    let held = object_id(&mut engine, "held");
    assert_inline_array(&engine.realm().vm.heap, held, 3, 4, SlabClass::Class2);
    engine
        .eval_script("for (var gi = 0; gi < 200; gi++) { ({ g: gi }); } 0")
        .expect("pressure");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("[held[0].v, held[1].v, held[2].v].join('')")
            .expect("held read"),
        "414243"
    );
    engine
        .eval_script("held.tag = { v: 44 }; 0")
        .expect("move held");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("held.tag.v + ':' + held[2].v")
            .expect("held after move"),
        "44:43"
    );
    let mut engine2 = Engine::new().expect("engine2");
    engine2
        .eval_script("var arr = [1, 2, 3]; var pair = Object.entries({ a: 1, b: 2 }); 0")
        .expect("clone setup");
    engine2.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let arr_id = object_id(&mut engine2, "arr");
    let pair_id = object_id(&mut engine2, "pair");
    assert_inline_array(&engine2.realm().vm.heap, arr_id, 3, 4, SlabClass::Class2);
    assert_inline_array(&engine2.realm().vm.heap, pair_id, 2, 2, SlabClass::Class1);
    let mut cloned = engine2.realm().vm.clone();
    let cloned_header = cloned.heap.header(arr_id);
    assert_ne!(cloned_header.flags & FLAG_INLINE_ELEMENTS, 0);
    assert_eq!(cloned.heap.inline_value(arr_id, 2).as_i32(), Some(3));
    let elements = cloned.heap.own_elements(arr_id).expect("clone move");
    let original = engine2.realm().vm.heap.header(arr_id);
    assert_ne!(original.flags & FLAG_INLINE_ELEMENTS, 0);
    let cloned_header = cloned.heap.header(arr_id);
    assert_eq!(cloned_header.flags & FLAG_INLINE_ELEMENTS, 0);
    assert_eq!(cloned_header.elements, Some(elements));
    assert_eq!(
        cloned
            .heap
            .elements
            .get_elem(elements, 2)
            .and_then(|v| v.as_i32()),
        Some(3)
    );
    assert_eq!(
        engine2.realm().vm.heap.inline_value(arr_id, 1).as_i32(),
        Some(2)
    );
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
    engine2.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(engine2.realm().vm.heap.miscounted(), []);
}

fn rand(state: &mut u64) -> u32 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*state >> 32) as u32
}

fn random_op(state: &mut u64) -> String {
    let pick = rand(state) % 50;
    let i = rand(state) % 8;
    let j = rand(state) % 9;
    let v = rand(state) % 100;
    let d = rand(state) % 3;
    let n = rand(state) % 8;
    match pick {
        0 => "$X.length".into(),
        1 => format!("$X[{i}]"),
        2 => format!("$X.at({i})"),
        3 => format!("$X.push({v})"),
        4 => "$X.pop()".into(),
        5 => "$X.shift()".into(),
        6 => format!("$X.unshift({v})"),
        7 => format!("$X.splice({i}, {d}, {v})"),
        8 => format!("$X[{i}] = {v}"),
        9 => format!("delete $X[{i}]"),
        10 => format!("$X.length = {n}"),
        11 => format!("$X.slice({i}, {j}).join(',')"),
        12 => format!("$X.concat([{v}]).join(',')"),
        13 => "$X.join('|')".into(),
        14 => format!("$X.indexOf({v})"),
        15 => format!("$X.lastIndexOf({v})"),
        16 => format!("$X.includes({v})"),
        17 => format!("$X.find(x => x > {v})"),
        18 => format!("$X.some(x => x > {v})"),
        19 => "$X.every(x => x >= 0)".into(),
        20 => format!("$X.map(x => x + {v}).join(',')"),
        21 => "$X.filter(x => x % 2 === 0).join(',')".into(),
        22 => "$X.reduce((s, x) => s + x, 0)".into(),
        23 => "$X.reverse().join(',')".into(),
        24 => "$X.sort((x, y) => x - y).join(',')".into(),
        25 => format!("$X.fill({v}, {i}, {j}).join(',')"),
        26 => "[...$X].join(',')".into(),
        27 => "Object.keys($X).join(',')".into(),
        28 => "Object.values($X).join(',')".into(),
        29 => "Object.entries($X).map(e => e[0] + ':' + e[1]).join(',')".into(),
        30 => "Object.getOwnPropertyNames($X).join(',')".into(),
        31 => "Reflect.ownKeys($X).join(',')".into(),
        32 => "JSON.stringify($X)".into(),
        33 => "JSON.stringify($X, ['0', '1'])".into(),
        34 => format!("Object.prototype.hasOwnProperty.call($X, {i})"),
        35 => format!("({i} in $X)"),
        36 => format!("$X.hasOwnProperty({i})"),
        37 => format!("$X.p = {v}"),
        38 => "delete $X.p".into(),
        39 => format!("$X['k'] = {v}"),
        40 => "delete $X['k']".into(),
        41 => format!(
            "Object.defineProperty($X, 'd', \
             {{value: {v}, writable: true, enumerable: true, configurable: true}})"
        ),
        42 => format!(
            "Object.defineProperty($X, '{i}', \
             {{value: {v}, writable: true, enumerable: true, configurable: true}})"
        ),
        43 => "(() => { let s = ''; for (const k in $X) s += k + ','; return s; })()".into(),
        44 => format!("$X.copyWithin(0, {i})"),
        45 => "Array.from($X).join(',')".into(),
        46 => "$X.flat().join(',')".into(),
        47 => "$X.reduceRight((s, x) => s + x, 0)".into(),
        48 => "$X.toString()".into(),
        _ => format!("Object.assign($X, {{m: {v}}})"),
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn inline_array_randomized_differential_against_moved_out() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
globalThis.snap = function (x) {
  const parts = ['len=' + x.length];
  for (let i = 0; i < x.length; i++) {
    parts.push(i in x ? 'i' + i + '=' + String(x[i]) : 'h' + i);
  }
  const names = Object.getOwnPropertyNames(x);
  parts.push('names=' + names.join(','));
  const props = [];
  for (const k of names) {
    if (k === 'length') continue;
    const d = Object.getOwnPropertyDescriptor(x, k);
    props.push(k + ':' + (d && 'value' in d ? String(d.value) : '?'));
  }
  parts.push('props=' + props.join(','));
  parts.push('json=' + JSON.stringify(x));
  return parts.join('|');
};
0
"#,
        )
        .expect("snap");
    for seed in 0..300u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1234_5678_9ABC_DEF0;
        let len = (seed % 5) as usize;
        let first = (len > 0).then(|| rand(&mut state) % 100);
        let mut literal = String::from("[");
        if first.is_some() {
            literal.push_str("__v0");
        }
        for i in 1..len {
            if i > 0 {
                literal.push_str(", ");
            }
            literal.push_str(&format!("{}", rand(&mut state) % 100));
        }
        literal.push(']');
        let setup = if len == 1 {
            let value = first.expect("first value");
            format!(
                "var __v0 = {value}; globalThis.a = Object.entries({{ k: __v0 }}); \
                 globalThis.b = a.slice(); b.push(999); b.pop(); 0"
            )
        } else if let Some(value) = first {
            format!(
                "var __v0 = {value}; globalThis.a = {literal}; globalThis.b = a.slice(); \
                 b.push(999); b.pop(); 0"
            )
        } else {
            format!(
                "globalThis.a = {literal}; globalThis.b = a.slice(); \
                 b.push(999); b.pop(); 0"
            )
        };
        engine
            .eval_script(&setup)
            .unwrap_or_else(|e| panic!("seed {seed} setup: {e:?}"));
        let a_id = object_id(&mut engine, "a");
        let a_header = engine.realm().vm.heap.header(a_id);
        if len > 0 {
            assert_ne!(a_header.flags & FLAG_INLINE_ELEMENTS, 0, "seed {seed}");
            assert_eq!(a_header.elements, None, "seed {seed}");
        }
        for chunk in (0..200).step_by(50) {
            let mut script = String::new();
            for step in chunk..chunk + 50 {
                let op = random_op(&mut state);
                let ea = op.replace("$X", "a");
                let eb = op.replace("$X", "b");
                script.push_str(&format!(
                    "{{ let ra = String({ea}); let rb = String({eb}); \
                     let sa = snap(a), sb = snap(b); \
                     if (ra !== rb || sa !== sb) throw new Error('seed {seed} \
                     step {step}: ' + ra + ' != ' + rb + ' snap ' + sa + ' vs ' + sb); }}\n"
                ));
            }
            engine
                .eval_script(&script)
                .unwrap_or_else(|e| panic!("seed {seed} step {chunk}: {e:?}"));
            engine.realm_mut().vm.collect_young(&mut DefaultHost);
        }
        engine
            .eval_script("globalThis.a = null; globalThis.b = null; 0")
            .expect("clear");
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert_eq!(engine.realm().vm.heap.miscounted(), [], "seed {seed}");
    }
}
