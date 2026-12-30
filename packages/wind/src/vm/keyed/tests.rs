// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Maps have to do what a list of names and values does, whatever holds them at the moment. The
//! list is written out in the script, so it does not depend on anything that is tested here.

use alloc::format;
use alloc::string::String;

use crate::Engine;
use crate::value::ShapeId;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

const MODEL: &str = "
    var o, names = [], values = [], bad = [], calls = 0, called = 0;
    const inherited = { setters: [], fixed: [], plain: [] };
    const random = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) | 0; return (seed >>> 8) % n };
    const key = (n) => n % 4 === 0 ? 'k' + n : n % 4 === 1 ? '' + n : n % 4 === 2 ? n
        : 'a longer name for number ' + n;
    const proto = (kind, universe) => {
        if (kind === 0) return Object.prototype;
        if (kind === 1) return null;
        const p = kind === 2 ? {} : Object.create({ up: 1 });
        for (let n = 0; n < universe; n += 5) {
            const name = String(key(n)), which = (n / 5) % 3;
            if (which === 0) { inherited.setters.push(name);
                Object.defineProperty(p, name, { get: () => 'got ' + name, set() { calls++ } }) }
            if (which === 1) { inherited.fixed.push(name); Object.defineProperty(p, name, { value: 'fixed' }) }
            if (which === 2) { inherited.plain.push(name); p[name] = 'plain' }
        }
        return p;
    };
    const start = (kind, universe) => { size = universe; o = Object.create(proto(kind, universe)) };
    const from_above = (name) => inherited.setters.includes(name) ? 'got ' + name
        : inherited.fixed.includes(name) ? 'fixed' : inherited.plain.includes(name) ? 'plain' : undefined;
    const write = (k, v) => {
        const at = names.indexOf(String(k)); o[k] = v;
        if (at >= 0) values[at] = v;
        else if (inherited.setters.includes(String(k))) called++;
        else if (!inherited.fixed.includes(String(k))) { names.push(String(k)); values.push(v) }
    };
    const forget = (name) => { const at = names.indexOf(name);
        if (at >= 0) { names.splice(at, 1); values.splice(at, 1) } };
    const check = (what, k) => {
        const at = names.indexOf(String(k)), value = at >= 0 ? values[at] : from_above(String(k));
        if (o[k] !== value) bad.push(what + ' reads ' + String(k));
        if ((k in o) !== (value !== undefined)) bad.push(what + ' has ' + String(k));
        if (Object.hasOwn(o, k) !== (at >= 0)) bad.push(what + ' owns ' + String(k));
        if (calls !== called) bad.push(what + ' calls ' + String(k));
    };
    const list = () => {
        const index = (name) => /^(0|[1-9][0-9]*)$/.test(name);
        const order = [...names.filter(index).sort((a, b) => a - b), ...names.filter((name) => !index(name))];
        const looped = []; for (const k in o) if (Object.hasOwn(o, k)) looped.push(k);
        const text = order.map((name) => JSON.stringify(name) + ':' + JSON.stringify(values[names.indexOf(name)]));
        if (Object.keys(o).join() !== order.join()) bad.push('keys ' + Object.keys(o) + ' not ' + order);
        if (looped.join() !== order.join()) bad.push('loop ' + looped + ' not ' + order);
        if (JSON.stringify(o) !== '{' + text.join() + '}') bad.push('json ' + JSON.stringify(o));
        for (const name of order) check('listing', name);
    };
    const step = (count) => {
        for (let i = 0; i < count; i++) {
            const k = key(random(size)), what = random(16);
            if (what < 7) write(k, what < 3 ? i : what < 5 ? 'text ' + i : { i });
            else if (what < 12) { if (!delete o[k]) bad.push('refused ' + String(k)); forget(String(k)) }
            else if (what === 12) { delete o.k4; forget('k4') }
            else if (what === 13) { delete o.k0; forget('k0') }
            else if (what === 14 && names.indexOf('k8') >= 0) { o.k8 = i; values[names.indexOf('k8')] = i }
            check('step ' + i, k);
        }
        list(); return bad.slice(0, 3).join(' | ');
    };";

#[test]
fn random_operations_do_what_a_list_does() {
    let zeal = cfg!(feature = "gc_zeal");
    let (rounds, steps) = if zeal { (3, 15) } else { (12, 80) };
    for universe in [6, 20, 60, 200] {
        for kind in 0..4 {
            let mut engine = Engine::new().expect("engine");
            let seed = universe * 31 + kind;
            let setup = format!("var seed = {seed}, size; {MODEL} start({kind}, {universe}); ''");
            engine.eval_script(&setup).expect("setup");
            for round in 0..rounds {
                let result = engine.eval_script(&format!("step({steps})")).expect("step");
                assert_eq!(result, "", "{universe} names, prototype {kind}, {round}");
                let vm = &mut engine.realm_mut().vm;
                if round % 3 == 2 {
                    vm.collect_garbage(&mut crate::DefaultHost);
                } else {
                    vm.collect_young(&mut crate::DefaultHost);
                }
            }
        }
    }
}

/// `Reflect` does not come through here, so it tells what a computed access has to find on
/// objects of every other kind.
#[test]
fn unusual_objects_and_keys_agree_with_reflection() {
    let source = "const bad = [], log = [], symbol = Symbol('s');
        class Hidden { #a = 1; b = 2; static is(o) { return #a in o } get c() { return 3 } }
        const slim = new Hidden(); for (let i = 0; i < 40; i++) slim['x' + i] = i; delete slim.x3;
        const makers = {
            array: () => [1, , 3], named: () => Object.assign([1, 2], { b: 3, '-1': 4 }), empty: () => [],
            fixed: () => Object.freeze({ b: 1, 1: 2 }), sealed: () => Object.seal({ b: 1, 1: 2 }),
            closed: () => Object.preventExtensions({ b: 1 }), accessor: () => ({ get b() { return 5 }, set b(v) { log.push(v) } }),
            child: () => Object.create([7, 8]), lower: () => Object.create(Object.freeze({ b: 1, 1: 2 })),
            hidden: () => new Hidden(), slim: () => slim, call: () => (function () { return arguments })(1, 2),
            text: () => new String('abc'), bytes: () => new Uint8Array([4, 5]), method: () => function b(a, c) {},
            proxy: () => new Proxy({ b: 1, 1: 2 }, {}), above: () => Object.create(new Proxy({ b: 1 }, {})),
            bound: () => (() => 1).bind(), regexp: () => /b/g, elements: () => ({ 1: 'one', b: 2, 70000: 3 }),
            date: () => Object.assign(new Date(0), { b: 2 }), map: () => Object.assign(new Map(), { b: 2 }),
            set: () => Object.assign(new Set(), { b: 2 }), buf: () => Object.assign(new ArrayBuffer(8), { b: 2 }),
            dateProxyProto: () => Object.setPrototypeOf(new Date(0), new Proxy({ b: 7 }, {})) };
        const keys = ['b', 'c', 'length', 'name', 'prototype', 'lastIndex', '__proto__', 'toString', '0', '1', '01', '-1',
            '1.5', '70000', '4294967295', '4294967294', 'getTime', 'byteLength', 'size',
            0, 1, 2, -1, 1.5, 70000, 4294967294, 4294967295, symbol, '', null,
            undefined, true, 'xbx'.slice(1, 2), { toString: () => 'b' }];
        const attempt = (f) => { try { const v = f(); return typeof v + String(v) } catch (e) { return e.name } };
        const all = (o) => Reflect.ownKeys(o).map((k) => { const d = Reflect.getOwnPropertyDescriptor(o, k);
            return String(k) + typeof d.value + String(d.value) + d.writable + d.enumerable + d.configurable }).join();
        const same = (what, a, b) => { if (a !== b) bad.push(what + ': ' + a + ' not ' + b) };
        for (const [name, make] of Object.entries(makers)) for (const k of keys) {
            const what = name + ' ' + attempt(() => String(k)), one = make(), two = make();
            same('read ' + what, attempt(() => one[k]), attempt(() => Reflect.get(two, k)));
            same('has ' + what, attempt(() => k in one), attempt(() => Reflect.has(two, k)));
            same('write ' + what, attempt(() => { one[k] = 9; return 1 }), attempt(() => { Reflect.set(two, k, 9); return 1 }));
            if (k !== '__proto__') same('wrote ' + what, all(one), all(two));
            same('delete ' + what, attempt(() => delete one[k]), attempt(() => Reflect.deleteProperty(two, k)));
            same('deleted ' + what, all(one), all(two));
        }
        same('brand', Hidden.is(slim), true);
        bad.slice(0, 5).join(' | ')";
    assert_eq!(eval(source), "");
}

#[test]
fn refusals_are_errors_in_strict_code_only() {
    let body = "const seen = [], attempt = (f) => { try { seen.push(f()) } catch (e) { seen.push(e.name) } };
        const fixed = Object.freeze({ k1: 1 }), child = Object.create(fixed), k = 'k' + 1;
        const own = Object.defineProperty({}, 'k1', { value: 1 });
        const map = Object.defineProperty({}, 'k1', { value: 1 }); for (let i = 2; i < 40; i++) map['k' + i] = i;
        for (const o of [fixed, own, map]) { attempt(() => delete o[k]); attempt(() => delete o.k1) }
        for (const o of [fixed, own, map, child]) attempt(() => { o[k] = 2; return o[k] });
        return seen.join()";
    let loose = eval(&format!("(function () {{ {body} }})()"));
    assert_eq!(loose, "false,false,false,false,false,false,1,1,1,1");
    let strict = eval(&format!("(function () {{ 'use strict'; {body} }})()"));
    assert_eq!(strict, ["TypeError"; 10].join(","));
}

/// Nothing here is cached, so a prototype can change at any time. The first assignments have
/// already found out that nothing above the map is in the way.
#[test]
fn a_prototype_that_changes_later_is_noticed() {
    let source = "const seen = [], m = {}, key = (n) => 'late' + n;
        for (let i = 0; i < 30; i++) m[key(i)] = i;
        Object.defineProperty(Object.prototype, 'late50', { set(v) { seen.push(v) }, configurable: true });
        Object.prototype.late51 = 'above'; Object.prototype[1234] = 'number';
        m[key(50)] = 'set'; seen.push(Object.hasOwn(m, 'late50'), m[key(51)], key(51) in m, m[1234], 1234 in m);
        delete Object.prototype.late50; delete Object.prototype.late51; delete Object.prototype[1234];
        m[key(50)] = 'own'; seen.push(m.late50, m[key(51)], key(51) in m, m[1234]);
        Object.setPrototypeOf(m, new Proxy({}, { get: (t, k) => 'proxy ' + String(k), has: () => true }));
        seen.push(m[key(60)], key(60) in m, m[key(1)]); seen.join()";
    let expected = "set,false,above,true,number,true,own,,false,,proxy late60,true,1";
    assert_eq!(eval(source), expected);
}

/// The loop writes to an object that has only elements itself, and a new index can still belong to
/// a prototype.
#[test]
fn a_new_index_asks_the_prototypes() {
    let source = "const seen = [], log = [], below = (p) => { const o = Object.create(p); o[2] = 'own'; return o };
        const proto = Object.defineProperties({}, { 30: { get: () => 'got', set(v) { log.push(v) } }, 31: { value: 'fixed' } });
        const trap = new Proxy({}, { set(t, k, v, r) { log.push(k); return Reflect.set(t, k, v, r) } });
        for (const p of [proto, trap, {}]) { const o = below(p);
            for (const i of [30, 31, 2, 3]) { o[i] = i; o[i] = i + 1 }
            seen.push(Object.keys(o).join('+') + ':' + o[30] + o[31] + o[2] + o[3]) }
        const text = new String('ab'); text[5] = 1; text[0] = 'x'; seen.push(text[0] + text[5]);
        seen.join() + '|' + log.join()";
    let expected = "2+3:gotfixed34,2+3+30+31:313234,2+3+30+31:313234,a1|30,31,2,30,31,3";
    assert_eq!(eval(source), expected);
}

#[test]
fn a_missing_key_leaves_no_name_behind() {
    let mut engine = Engine::new().expect("engine");
    let setup = "const small = { a: 1 }, map = {}, list = [1], ids = { 5: 1 };
        for (let i = 0; i < 40; i++) map['key' + i] = i;
        function ask(from) { let found = 0;
            for (let i = from; i < from + 50; i++) for (const o of [small, map, list, ids]) {
                if (o['absent' + i] !== undefined) found++; if ('absent' + i in o) found++;
                if (o[i] !== undefined || o['' + i] !== undefined || i in o) found++;
                if (o !== list && !(delete o['absent' + i] && delete o[i])) found++;
            } return found }
        ask(1000)";
    assert_eq!(engine.eval_script(setup).expect("setup"), "0");
    assert_eq!(engine.eval_script("ask(3000)").expect("ask"), "0");
    let before = engine.realm().vm.atoms.live_len();
    assert_eq!(engine.eval_script("ask(5000)").expect("ask"), "0");
    assert_eq!(engine.realm().vm.atoms.live_len(), before);
}

fn has_shape(engine: &mut Engine, expression: &str) -> bool {
    let source = format!("globalThis.probe = {expression}; 0");
    engine.eval_script(&source).expect(&source);
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern("probe");
    let value = vm.global_binding(atom).expect("probe").value;
    vm.heap.shape_of(value.as_object().expect("object")) != ShapeId::DICT
}

#[test]
fn an_object_keeps_a_shape_when_it_loses_a_name() {
    let mut engine = Engine::new().expect("engine");
    for (body, keeps) in [
        ("delete o.a", true),
        ("delete o.b; o.b = 1; delete o.b", true),
        ("delete o.a; delete o.b; delete o.c", true),
        ("delete o['c' + '']", true),
        // The first two names have led to these shapes before.
        ("delete o['a' + '']", true),
        (
            "for (let i = 0; i < 20; i++) o['m' + i] = i; delete o['m' + 3]",
            false,
        ),
        ("o.x1 = 1; o.x2 = 1; delete o['x' + 1]", false),
    ] {
        let source = format!("(() => {{ const o = {{ a: 1, b: 2, c: 3 }}; {body}; return o }})()");
        assert_eq!(has_shape(&mut engine, &source), keeps, "{body}");
    }
    let source = "(() => { class P { #hidden = 5; constructor() { this.a = 1; this.b = 2; this.c = 3 }
            read() { return [this.#hidden, this.a, this.b, this.c].join() } }
        const seen = [];
        for (let i = 0; i < 4; i++) { const p = new P(); delete p.a; seen.push(p.read());
            p.d = 4; p.a = 6; seen.push(p.read(), Object.keys(p).join('')); delete p.d; seen.push(p.read()) }
        return [...new Set(seen)].join('|') })()";
    assert_eq!(eval(source), "5,,2,3|5,6,2,3|bcda");
}

/// Shapes are never freed. A page that gives every request an id of its own must not get one for
/// each of them, whether it deletes the ids again or uses a new object each time.
#[test]
fn keys_that_never_repeat_do_not_pile_up_shapes() {
    let mut engine = Engine::new().expect("engine");
    let setup = "const pending = {}; let next = 0;
        function requests(n) { for (let i = 0; i < n; i++) { const id = 'request' + next++;
            pending[id] = i; if (i % 3) delete pending[id]; else delete pending['request' + (next - 10)];
            const one = {}; one['only' + next] = 1; one['also' + next] = 2; delete one['only' + next];
        } return Object.keys(pending).length < 12 }
        requests(300)";
    assert_eq!(engine.eval_script(setup).expect("setup"), "true");
    let before = engine.realm().vm.heap.shapes.len();
    assert_eq!(engine.eval_script("requests(3000)").expect("more"), "true");
    let added = engine.realm().vm.heap.shapes.len() - before;
    assert!(added < 50, "{added} shapes");
}

#[test]
fn properties_outside_the_cell_move_up_when_one_is_deleted() {
    let source = "const bad = [];
        for (let size = 1; size <= 24; size++) for (let gone = 0; gone < size; gone++) {
            const o = {}, left = [];
            for (let i = 0; i < size; i++) { o['p' + i] = { i }; if (i !== gone) left.push('p' + i) }
            eval('delete o.p' + gone);
            const same = left.every((name) => o[name].i === Number(name.slice(1)));
            if (!same || Object.keys(o).join() !== left.join()) bad.push([size, gone]);
            o.last = 'end';
            if (o.last !== 'end' || Object.keys(o).length !== size) bad.push(['last', size, gone]);
        }
        bad.join(' ')";
    assert_eq!(eval(source), "");
}

/// Own-slot keyed reads must fall back cleanly for inherited keys, accessors, dense elements,
/// and string indexing.
#[test]
fn keyed_read_fast_path_handles_own_inherited_accessors_and_elements() {
    let source = "(() => {
        const base = { inh: 2 }, o = Object.create(base);
        o.a = 1;
        const k1 = 'a', k2 = 'inh';
        const a1 = o[k1], a2 = o[k1], i1 = o[k2];
        const acc = { get g() { return 3 } };
        const g1 = acc['g'], g2 = acc['g'];
        const el = { a: 1 }; el[0] = 9;
        const e1 = el['a'], e2 = el['0'];
        const s1 = 'hello'[1], s2 = String('hello'[9]);
        return [a1, a2, i1, g1, g2, e1, e2, s1, s2].join();
    })()";
    assert_eq!(eval(source), "1,1,2,3,3,1,9,e,undefined");
}

/// Dictionary keyed reads must hit own data entries, run accessors, fall back to prototypes
/// after deletion, and leave null-prototype misses and element-bearing dictionaries intact.
#[test]
fn keyed_read_dict_fast_path_handles_own_accessors_deleted_and_elements() {
    let mut engine = Engine::new().expect("engine");
    let setup = "(() => {
        const base = { k2: 'proto', inh: 99 };
        const dict = Object.create(base);
        for (let i = 0; i < 40; i++) dict['k' + i] = i;
        Object.defineProperty(dict, 'getOnly', {
            get() { return this.k1 + 10 },
            configurable: true,
        });
        Object.defineProperty(dict, 'setOnly', { set() {}, configurable: true });
        delete dict.k2;
        globalThis.probe = dict;
        const k1 = 'k' + 1, k2 = 'k' + 2, kg = 'getOnly', ks = 'setOnly';
        const d1 = dict[k1], d2 = dict[k1], del = dict[k2], inh = dict['inh'];
        const g1 = dict[kg], g2 = dict[kg];
        const s1 = String(dict[ks]), s2 = String(dict[ks]);
        const bare = Object.create(null);
        for (let i = 0; i < 40; i++) bare['b' + i] = i;
        const bm = String(bare['missing']), bh = bare['b' + 7];
        const withEl = {};
        for (let i = 0; i < 40; i++) withEl['e' + i] = i;
        withEl[0] = 77;
        const we0 = withEl['0'], we5 = withEl['e' + 5];
        return [d1, d2, del, inh, g1, g2, s1, s2, bm, bh, we0, we5].join();
    })()";
    assert_eq!(
        engine.eval_script(setup).expect("setup"),
        "1,1,proto,99,11,11,undefined,undefined,undefined,7,77,5"
    );
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern("probe");
    let value = vm.global_binding(atom).expect("probe").value;
    assert_eq!(
        vm.heap.shape_of(value.as_object().expect("object")),
        ShapeId::DICT
    );
}

#[test]
fn dense_array_holes_and_oob_respect_prototypes() {
    let source = "\
        function readAt(a, i) { return a[i]; }\
        const clean = [, 10, , 30];\
        const sparse = new Array(2000000);\
        sparse[5] = 50;\
        const ownAcc = [1, 2];\
        Object.defineProperty(ownAcc, 0, { get() { return 77; } });\
        let r1 = [];\
        for (let k = 0; k < 5; k++) {\
          r1 = [\
            String(readAt(clean, 0)), String(readAt(clean, 1)),\
            String(readAt(clean, 2)), String(readAt(clean, 9)),\
            String(readAt([], 0)), String(readAt(sparse, 0)),\
            String(readAt(sparse, 5)), String(readAt(ownAcc, 0)),\
          ];\
        }\
        Array.prototype[0] = 'ap0';\
        Object.defineProperty(Array.prototype, 2, {\
          get() { return 'apg2'; }, configurable: true,\
        });\
        const r2 = [\
          String(readAt(clean, 0)), String(readAt(clean, 1)),\
          String(readAt(clean, 2)), String(readAt(clean, 9)),\
          String(readAt([], 0)), String(readAt(sparse, 0)),\
        ];\
        delete Array.prototype[0];\
        delete Array.prototype[2];\
        const r3 = [String(readAt(clean, 0)), String(readAt(clean, 2))];\
        Object.prototype[0] = 'op0';\
        Object.defineProperty(Object.prototype, 9, {\
          get() { return 'opg9'; }, configurable: true,\
        });\
        const r4 = [\
          String(readAt(clean, 0)), String(readAt(clean, 2)),\
          String(readAt(clean, 9)), String(readAt([], 0)),\
        ];\
        delete Object.prototype[0];\
        delete Object.prototype[9];\
        Array.prototype[0] = 'preA';\
        Object.defineProperty(Object.prototype, 2, {\
          get() { return 'preO'; }, configurable: true,\
        });\
        function readCold(a, i) { return a[i]; }\
        const r5 = [\
          String(readCold(clean, 0)), String(readCold(clean, 2)),\
          String(readCold(clean, 9)),\
        ];\
        delete Array.prototype[0];\
        delete Object.prototype[2];\
        const r6 = [String(readCold(clean, 0)), String(readCold(clean, 2))];\
        [r1.join(), r2.join(), r3.join(), r4.join(), r5.join(), r6.join()].join('|')";
    assert_eq!(
        eval(source),
        "undefined,10,undefined,undefined,undefined,undefined,50,77|\
         ap0,10,apg2,undefined,ap0,ap0|undefined,undefined|\
         op0,undefined,opg9,op0|preA,preO,undefined|undefined,undefined"
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        let setup = "const holey = new Array(500); \
            function probe(start) { let found = 0; \
              for (let i = start; i < start + 500; i++) \
                if (holey[i] !== undefined) found++; \
              return found; } \
            probe(0)";
        assert_eq!(engine.eval_script(setup).expect("setup"), "0");
        let before = engine.realm().vm.atoms.live_len();
        assert_eq!(engine.eval_script("probe(10000)").expect("probe"), "0");
        assert_eq!(engine.realm().vm.atoms.live_len(), before);
    }
}

#[test]
fn dense_array_hole_shortcut_skips_exotic_keys_and_receivers() {
    let source = "\
        function readAt(a, i) { return a[i]; }\
        function readPlus(a, i) { return a[i + 1]; }\
        const arr = [10, , 30];\
        Array.prototype['-1'] = 'neg';\
        Array.prototype['1.5'] = 'frac';\
        Object.prototype[4294967295] = 'maxu32';\
        const special = [\
          String(readAt(arr, -1)), String(readAt(arr, 1.5)),\
          String(readAt(arr, -0)), String(readAt([, 2], -0)),\
          String(readAt(arr, 4294967295)), String(readPlus(arr, -1.0)),\
          String(readPlus(arr, 0.0)), String(readPlus(arr, 1.0)),\
        ];\
        delete Array.prototype['-1'];\
        delete Array.prototype['1.5'];\
        delete Object.prototype[4294967295];\
        const ta = new Int32Array([4, 5]);\
        Array.prototype[5] = 'ap5';\
        Object.prototype[5] = 'op5';\
        const taRes = [\
          String(readAt(ta, 0)), String(readAt(ta, 2)),\
          String(readAt(ta, 5)), String(readAt(ta, -1)),\
        ];\
        delete Array.prototype[5];\
        delete Object.prototype[5];\
        function argTest(a, b) {\
          return [String(readAt(arguments, 0)), String(readAt(arguments, 1)),\
            String(readAt(arguments, 2)), String(readAt(arguments, 5))].join();\
        }\
        function argStrict(a, b) {\
          'use strict';\
          return [String(readAt(arguments, 0)), String(readAt(arguments, 1)),\
            String(readAt(arguments, 5))].join();\
        }\
        Object.prototype[5] = 'argProto';\
        const argRes = [argTest(7), argStrict(8)];\
        delete Object.prototype[5];\
        const proxied = [, 2];\
        const proxyLog = [];\
        Object.setPrototypeOf(proxied, new Proxy({}, {\
          get(t, k) { proxyLog.push(String(k)); return 'p:' + String(k); },\
        }));\
        const proxyRes = [\
          String(readAt(proxied, 0)), String(readAt(proxied, 1)),\
          String(readAt(proxied, 4)), proxyLog.join('+'),\
        ];\
        const replaced = [, 2, , 4];\
        Object.setPrototypeOf(replaced, { 0: 'rep0', get 2() { return 'repg2'; } });\
        const repRes1 = [\
          String(readAt(replaced, 0)), String(readAt(replaced, 1)),\
          String(readAt(replaced, 2)), String(readAt(replaced, 5)),\
        ];\
        Object.setPrototypeOf(replaced, null);\
        const repRes2 = [\
          String(readAt(replaced, 0)), String(readAt(replaced, 1)),\
          String(readAt(replaced, 5)),\
        ];\
        class Sub extends Array {}\
        const sub = new Sub(3);\
        sub[1] = 9;\
        const subClean = [\
          String(readAt(sub, 0)), String(readAt(sub, 1)), String(readAt(sub, 5)),\
        ];\
        Sub.prototype[0] = 'sub0';\
        const subDirty = [String(readAt(sub, 0)), String(readAt(sub, 2))];\
        [special.join(), taRes.join(), argRes.join(';'), proxyRes.join(),\
          repRes1.join(), repRes2.join(), subClean.join(), subDirty.join()].join('|')";
    assert_eq!(
        eval(source),
        "neg,frac,10,undefined,maxu32,10,undefined,30|\
         4,undefined,undefined,undefined|\
         7,undefined,undefined,argProto;8,undefined,argProto|\
         p:0,2,p:4,0+4|rep0,2,repg2,undefined|undefined,2,undefined|\
         undefined,9,undefined|sub0,undefined"
    );
}

/// String-keyed dynamic-shape writes must match V8 across inline/overflow slots, frozen/sealed
/// objects, read-only properties, prototype/own accessors, proxies, and element-bearing objects.
#[test]
fn keyed_write_fast_path_handles_edge_cases() {
    let source = r#"(() => {
        const strictFail = (fn) => { try { fn(); return "ok"; } catch (e) { return e.name; } };
        const results = [];
        {
            const o = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9 };
            const ks = ["a", "b", "c", "i"];
            for (let n = 0; n < 8; n++) o[ks[n & 3]] = n;
            o[ks[0]] = { x: 42 };
            o[ks[3]] = "hello" + 1;
            results.push([o.a.x, o.b, o.c, o.i].join(","));
        }
        {
            const o = Object.freeze({ a: 1, b: 2 });
            o["a"] = 9;
            const s = strictFail(() => { "use strict"; o["a"] = 10; });
            results.push([o.a, o.b, s].join(","));
        }
        {
            const o = Object.seal({ a: 1 });
            o["a"] = 7;
            o["b"] = 9;
            const s1 = strictFail(() => { "use strict"; o["a"] = 8; });
            const s2 = strictFail(() => { "use strict"; o["b"] = 10; });
            results.push([o.a, "b" in o, s1, s2].join(","));
        }
        {
            const o = { a: 1 };
            Object.defineProperty(o, "r", { value: 5, writable: false, configurable: true });
            o["r"] = 6;
            const s = strictFail(() => { "use strict"; o["r"] = 7; });
            results.push([o.r, s].join(","));
        }
        {
            const hits = [];
            const p = { set x(v) { hits.push(v); } };
            const o1 = Object.create(p);
            o1["x"] = 4;
            const o2 = Object.create(p);
            Object.defineProperty(o2, "x", {
                value: 1, writable: true, enumerable: true, configurable: true,
            });
            o2["x"] = 8;
            results.push([hits.join("/"), o2.x, Object.hasOwn(o1, "x")].join(","));
        }
        {
            let saved = 0;
            const o = {
                get ro() { return 3; },
                get rw() { return saved; },
                set rw(v) { saved = v * 2; },
            };
            o["ro"] = 9;
            const s = strictFail(() => { "use strict"; o["ro"] = 10; });
            o["rw"] = 6;
            results.push([o.ro, s, o.rw].join(","));
        }
        {
            const log = [];
            const t = { a: 1 };
            const px = new Proxy(t, {
                set(target, k, v) { log.push(k + "=" + v); target[k] = v; return true; },
            });
            px["a"] = 3;
            results.push([log.join("/"), t.a].join(","));
        }
        {
            const p = { a: 1 };
            const c = Object.create(p);
            const read = (x) => x.a;
            const before = [read(c), read(c)];
            p["a"] = 1;
            const same = read(c);
            p["a"] = 42;
            const after = read(c);
            results.push([before.join("/"), same, after].join(","));
        }
        {
            const o = { k123: 1 };
            const fresh = "k" + (100 + 23);
            o[fresh] = 99;
            const e = { a: 1 };
            e[0] = 10;
            e["0"] = 20;
            e["a"] = 30;
            results.push([o.k123, e[0], e.a].join(","));
        }
        return results.join(" | ");
    })()"#;
    let expected = "42,5,6,hello1 | 1,2,TypeError | 8,false,ok,TypeError | 5,TypeError \
                    | 4,8,false | 3,TypeError,12 | a=3,3 | 1/1,1,42 | 99,20,30";
    assert_eq!(eval(source), expected);
}

/// Overwriting an old-generation object with a young value must trip the write barrier, and
/// bit-identical prototype writes must leave the prototype epoch unchanged.
#[test]
fn keyed_write_fast_path_preserves_gc_barrier_and_proto_epoch() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var o = { a: 1, b: 2 };
        var p = { a: 1 };
        var c = Object.create(p);
        function read(x) { return x.a; }
        function miss(x) { return x.nope; }
        function sameProto() { p["a"] = 1; }
        function bumpProto() { p["a"] = 42; }
        read(c); read(c); miss(c);
        ""
    "#;
    engine.eval_script(setup).expect("setup");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    engine
        .eval_script(r#"var ka = "a", kb = "b"; o[ka] = { v: 77 }; o[kb] = 9;"#)
        .expect("write");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(
        engine.eval_script("o.a.v + ':' + o.b").expect("read"),
        "77:9"
    );
    let before_same = engine.realm().vm.heap.shapes.global_proto_epoch();
    engine.eval_script("sameProto(); ''").expect("sameProto");
    let after_same = engine.realm().vm.heap.shapes.global_proto_epoch();
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(after_same, before_same);
    }
    engine.eval_script("bumpProto(); ''").expect("bumpProto");
    let after_bump = engine.realm().vm.heap.shapes.global_proto_epoch();
    assert!(after_bump > after_same);
    assert_eq!(engine.eval_script("read(c)").expect("read c"), "42");
}

#[test]
fn dict_keyed_write_barriers_flags_and_split_proto_guards() {
    let out = eval(
        r#"(() => {
            "use strict";
            const d = {};
            for (let i = 0; i < 75; i++) d["row" + i] = i;
            const k0 = "row0", k1 = "row1", k2 = "row2";
            d[k0] = { v: 123 };
            d[k1] = 1;
            d[k2] = 0;
            d[k2] = -0;
            const negZero = Object.is(d[k2], -0);
            Object.defineProperty(d, "ro", { value: 5, writable: false });
            let roErr = "";
            try { d["ro"] = 6; } catch (e) { roErr = e.name; }
            let accVal = 0;
            Object.defineProperty(d, "acc", { set(v) { accVal = v; } });
            d["acc"] = 88;
            const ne = {};
            for (let i = 0; i < 75; i++) ne["n" + i] = i;
            Object.preventExtensions(ne);
            ne["n0"] = 42;
            let neErr = "";
            try { ne["brand_new"] = 1; } catch (e) { neErr = e.name; }
            const parse = (s) => s.split("&").reduce((o, p) => {
                const [k, v] = p.split("=");
                o[k] = v;
                return o;
            }, {});
            const r1 = parse("utm_source=mail&id=42&q=ok");
            let setterVal = "";
            Object.defineProperty(Object.prototype, "id", {
                configurable: true,
                set(v) { setterVal = v; },
            });
            const r2 = parse("utm_source=mail&id=99&q=ok");
            delete Object.prototype.id;
            Object.defineProperty(Object.prototype, "utm_source", {
                configurable: true,
                value: "fixed",
                writable: false,
            });
            let roProtoErr = "";
            try { parse("utm_source=mail&id=42&q=ok"); } catch (e) { roProtoErr = e.name; }
            delete Object.prototype.utm_source;
            const p = {};
            Object.defineProperty(p, "0", { value: 1, writable: false });
            const c = Object.create(p);
            let idxErr = "";
            try { c["0"] = 2; } catch (e) { idxErr = e.name; }
            c["01"] = 7;
            return [
                d[k0].v, negZero, roErr, d.ro, accVal, ne.n0, neErr,
                r1.utm_source + ":" + r1.id + ":" + r1.q,
                setterVal + ":" + Object.hasOwn(r2, "id"),
                roProtoErr, idxErr, c["01"],
            ].join("|");
        })()"#,
    );
    assert_eq!(
        out,
        "123|true|TypeError|5|88|42|TypeError|mail:42:ok|99:false|TypeError|TypeError|7"
    );
}

#[test]
fn dict_keyed_write_preserves_gc_barrier_and_proto_epoch() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var d = {}, dp = {};
        for (var i = 0; i < 75; i++) { d["row" + i] = i; dp["row" + i] = i; }
        var child = Object.create(dp);
        function read(x) { return x.row0; }
        read(child); read(child);
        var k0 = "row0", k1 = "row1";
        ""
    "#;
    engine.eval_script(setup).expect("setup");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    engine
        .eval_script(r#"d[k0] = { v: 321 }; d[k1] = 1; "a=1&id=2".split("&"); ''"#)
        .expect("write");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(
        engine.eval_script("d[k0].v + ':' + d[k1]").expect("read d"),
        "321:1"
    );
    let before_same = engine.realm().vm.heap.shapes.global_proto_epoch();
    engine.eval_script("dp[k0] = 0; ''").expect("same proto");
    let after_same = engine.realm().vm.heap.shapes.global_proto_epoch();
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(after_same, before_same);
    }
    engine.eval_script("dp[k0] = 99; ''").expect("bump proto");
    let after_bump = engine.realm().vm.heap.shapes.global_proto_epoch();
    assert!(after_bump > after_same);
    assert_eq!(engine.eval_script("read(child)").expect("read c"), "99");
    engine
        .eval_script("var nf = 'added_key'; dp[nf] = 55; ''")
        .expect("add proto");
    assert_eq!(
        engine.eval_script("child.added_key").expect("read added"),
        "55"
    );
}

#[test]
fn symbol_reads_cover_shapes_dicts_arrays_strings_accessors_and_exotics() {
    let source = r#"
        const s1 = Symbol("s1"), s2 = Symbol("s2"), sMiss = Symbol("miss");
        const sGet = Symbol("get"), sMeth = Symbol("meth");
        const proto = { [s2]: "p", [sMeth]() { return this.x; } };
        Object.defineProperty(proto, sGet, {
            get() { return this.x * 10; },
            configurable: true,
        });
        const o = Object.assign(Object.create(proto), { x: 3, [s1]: "own" });
        const wide = {
            a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
            [s1]: "wide",
        };
        const dict = {};
        for (let i = 0; i < 80; i++) dict["k" + i] = i;
        dict[s1] = "dict";
        Object.defineProperty(dict, sGet, { get() { return 99; }, configurable: true });
        const arr = [1, 2, 3];
        const arrOwn = [1, 2];
        arrOwn[s1] = "arr";
        const nul = Object.create(null);
        nul[s1] = "nul";
        const ownGet = { x: 5 };
        Object.defineProperty(ownGet, sGet, {
            get() { return this.x + 1; },
            configurable: true,
        });
        const log = [];
        const px = new Proxy({ [s1]: "px" }, {
            get(t, k) { log.push(String(k)); return t[k]; },
        });
        globalThis[s1] = "glob";
        class Secret { #a = 42; [s1] = "pub"; getA() { return this.#a; } }
        const sec = new Secret();
        const out = [];
        for (let i = 0; i < 3; i++) {
            out.length = 0;
            out.push(
                o[s1], o[s2], String(o[sMiss]), o[sGet], o[sMeth](),
                wide[s1], dict[s1], dict[sGet], String(dict[sMiss]),
                typeof arr[Symbol.iterator], String(arr[sMiss]), arrOwn[s1],
                nul[s1], String(nul[sMiss]), ownGet[sGet],
                px[s1], globalThis[s1],
                typeof "abc"[Symbol.iterator], String("abc"[sMiss]),
                sec[s1], sec.getA(), Object.getOwnPropertySymbols(sec).length,
            );
        }
        delete globalThis[s1];
        out.join("|") + "||" + log.join(",")
    "#;
    assert_eq!(
        eval(source),
        "own|p|undefined|30|3|wide|dict|99|undefined|function|undefined|arr|nul|undefined|6|\
         px|glob|function|undefined|pub|42|1||Symbol(s1),Symbol(s1),Symbol(s1)"
    );
}

#[test]
fn symbol_reads_invalidate_on_prototype_and_string_proto_mutations() {
    let source = r#"
        const s = Symbol("dyn");
        const proto = { [s]: 1 };
        const o = Object.assign(Object.create(proto), { x: 4 });
        const r1 = o[s];
        const r2 = o[s];
        proto[s] = 2;
        const r3 = o[s];
        delete proto[s];
        const r4 = String(o[s]);
        Object.defineProperty(proto, s, {
            get() { return this.x * 5; },
            configurable: true,
        });
        const r5 = o[s];
        const log = [];
        const pxProto = new Proxy({ [s]: 77 }, {
            get(t, k, r) { log.push(String(k) + ":" + (r === o)); return t[k]; },
        });
        Object.setPrototypeOf(o, pxProto);
        const r6 = o[s];
        String.prototype[s] = "str";
        const r7 = "hi"[s];
        Object.defineProperty(String.prototype, s, {
            get() { return "g:" + this; },
            configurable: true,
        });
        const r8 = "hi"[s];
        delete String.prototype[s];
        const r9 = String("hi"[s]);
        [r1, r2, r3, r4, r5, r6, log.join(","), r7, r8, r9].join("|")
    "#;
    assert_eq!(
        eval(source),
        "1|1|2|undefined|20|77|Symbol(dyn):true|str|g:hi|undefined"
    );
}

#[test]
fn symbol_writes_cover_shapes_overflow_dicts_adds_and_bailouts() {
    let source = r#"
        const s1 = Symbol("s1"), s2 = Symbol("s2"), sSet = Symbol("set");
        const sRo = Symbol("ro"), sNew = Symbol("new");
        const proto = { [s1]: 1 };
        let pSetVal = 0;
        Object.defineProperty(proto, sSet, {
            set(v) { pSetVal = v + this.x; },
            configurable: true,
        });
        Object.defineProperty(proto, sRo, { value: 5, writable: false, configurable: true });
        const o = Object.assign(Object.create(proto), { x: 10, [s1]: 2 });
        for (let i = 0; i < 4; i++) o[s1] = i;
        const c = Object.assign(Object.create(proto), { x: 10 });
        const cBefore = c[s1];
        proto[s1] = 99;
        const cAfter = c[s1];
        c[sSet] = 7;
        let roErr = "";
        try { (function() { "use strict"; c[sRo] = 8; })(); } catch (e) { roErr = e.name; }
        const wide = {
            a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
            [s1]: 1,
        };
        wide[s1] = "w2";
        const dict = {};
        for (let i = 0; i < 80; i++) dict["k" + i] = i;
        dict[s1] = "d1";
        dict[s1] = "d2";
        dict[s2] = "dnew";
        const fresh = { b: 1 };
        fresh[s2] = 20;
        fresh.a = 2;
        fresh[s1] = 10;
        const keyOrder = Reflect.ownKeys(fresh).map(String).join(",");
        const ownRo = {};
        Object.defineProperty(ownRo, sRo, { value: 3, writable: false });
        let ownRoErr = "";
        try {
            (function() { "use strict"; ownRo[sRo] = 4; })();
        } catch (e) { ownRoErr = e.name; }
        let ownSetVal = 0;
        const ownSet = {};
        Object.defineProperty(ownSet, sSet, { set(v) { ownSetVal = v; } });
        ownSet[sSet] = 44;
        const sealed = Object.preventExtensions({});
        let extErr = "";
        try {
            (function() { "use strict"; sealed[sNew] = 1; })();
        } catch (e) { extErr = e.name; }
        const log = [];
        const px = new Proxy({}, {
            set(t, k, v) { log.push(String(k) + "=" + v); t[k] = v; return true; },
        });
        px[s1] = 55;
        globalThis[s1] = 123;
        const gVal = globalThis[s1];
        delete globalThis[s1];
        [
            o[s1], cBefore, cAfter, pSetVal, roErr, wide[s1], dict[s1], dict[s2],
            keyOrder, ownRo[sRo], ownRoErr, ownSetVal, extErr, px[s1], log.join(","), gVal,
        ].join("|")
    "#;
    assert_eq!(
        eval(source),
        "3|1|99|17|TypeError|w2|d2|dnew|b,a,Symbol(s2),Symbol(s1)|3|TypeError|44|TypeError|\
         55|Symbol(s1)=55|123"
    );
}

#[test]
fn symbol_in_operator_covers_own_proto_undefined_getters_and_exotics() {
    let source = r#"
        const s1 = Symbol("s1"), s2 = Symbol("s2"), sUndef = Symbol("undef");
        const sMiss = Symbol("miss"), sGet = Symbol("get"), sDyn = Symbol("dyn");
        let getCalls = 0;
        const proto = { [s2]: 42, [sUndef]: undefined };
        Object.defineProperty(proto, sGet, {
            get() { getCalls++; return 1; },
            configurable: true,
        });
        const o = Object.assign(Object.create(proto), { [s1]: 1 });
        const wide = {
            a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
            [s1]: 1,
        };
        const dict = {};
        for (let i = 0; i < 80; i++) dict["k" + i] = i;
        dict[s1] = 1;
        const arr = [1, 2];
        arr[s1] = 1;
        const nul = Object.create(null);
        nul[s1] = 1;
        const ownGet = {};
        Object.defineProperty(ownGet, sGet, { get() { getCalls++; return 2; } });
        const out = [];
        for (let i = 0; i < 3; i++) {
            out.length = 0;
            out.push(
                s1 in o, s2 in o, sUndef in o, sMiss in o, sGet in o, sGet in ownGet,
                s1 in wide, s1 in dict, sMiss in dict, s1 in arr, Symbol.iterator in arr,
                s1 in nul, sMiss in nul, sDyn in o,
            );
        }
        proto[sDyn] = 1;
        const d1 = sDyn in o;
        proto[sDyn] = undefined;
        const d2 = sDyn in o;
        delete proto[sDyn];
        const d3 = sDyn in o;
        const log = [];
        const px = new Proxy({ [s1]: 1 }, {
            has(t, k) { log.push("t:" + String(k)); return k in t; },
        });
        const pxHit = s1 in px;
        const pxProto = new Proxy({ [sDyn]: 1 }, {
            has(t, k) { log.push("p:" + String(k)); return k in t; },
        });
        Object.setPrototypeOf(o, pxProto);
        const pxProtoHit = sDyn in o;
        const errs = [];
        for (const bad of [42, null, "str"]) {
            try { s1 in bad; errs.push("no"); } catch (e) { errs.push(e.name); }
        }
        out.join(",") + "|" + [
            d1, d2, d3, getCalls, pxHit, pxProtoHit, log.join(","), errs.join(","),
        ].join("|")
    "#;
    assert_eq!(
        eval(source),
        "true,true,true,false,true,true,true,true,false,true,true,true,false,false|\
         true|true|false|0|true|true|t:Symbol(s1),p:Symbol(dyn)|TypeError,TypeError,TypeError"
    );
}

#[test]
fn recorded_transition_and_small_index_keyed_writes_preserve_semantics() {
    let source = r#"(() => {
        const strictErr = (fn) => { try { fn(); return "ok"; } catch (e) { return e.name; } };
        const out = [];
        const makeEnum = () => {
            var E;
            (function (E) { E[(E["A"] = 0)] = "A"; E[(E["B"] = 1)] = "B"; })(E || (E = {}));
            return E;
        };
        let reuse;
        for (let i = 0; i < 6; i++) {
            const e = makeEnum();
            if (i === 0) reuse = e;
            reuse[(reuse["A"] = i)] = "A" + i;
            reuse[(reuse["B"] = i + 1)] = "B" + i;
        }
        out.push([reuse.A, reuse.B, reuse[5], reuse[6], Object.keys(reuse).join(",")].join(":"));
        const src = {
            k0: 0, k1: 1, k2: 2, k3: 3, k4: 4, k5: 5,
            k6: 6, k7: 7, k8: 8, k9: 9, k10: 10, k11: 11,
        };
        let copied;
        for (let r = 0; r < 4; r++) {
            copied = {};
            for (const k in src) copied[k] = src[k] + r;
        }
        out.push([copied.k0, copied.k7, copied.k11, Object.keys(copied).length].join(":"));
        const p = { tag: 77 };
        const oProto = {};
        const kProto = "__proto__";
        oProto[kProto] = p;
        const nProto = Object.create(null);
        nProto[kProto] = 42;
        out.push([
            Object.getPrototypeOf(oProto) === p,
            oProto.tag,
            Object.hasOwn(oProto, kProto),
            Object.getPrototypeOf(nProto) === null,
            nProto[kProto],
            Object.hasOwn(nProto, kProto),
        ].join(":"));
        const fillAB = (o) => { o["a"] = 1; o["b"] = 2; return o; };
        const fillABStrict = (o) => { "use strict"; o["a"] = 1; o["b"] = 2; return o; };
        for (let i = 0; i < 4; i++) { fillAB({}); const e = {}; e[0] = "x"; e[1] = "y"; }
        const setLog = [];
        Object.defineProperty(Object.prototype, "a", {
            configurable: true,
            set(v) { setLog.push("a=" + v); },
        });
        const afterSet = fillAB({});
        delete Object.prototype.a;
        Object.defineProperty(Object.prototype, "b", {
            configurable: true,
            value: 99,
            writable: false,
        });
        const afterRo = fillAB({});
        const afterRoVal = afterRo.b;
        const roStrict = strictErr(() => fillABStrict({}));
        delete Object.prototype.b;
        Object.defineProperty(Object.prototype, "0", {
            configurable: true,
            set(v) { setLog.push("0=" + v); },
        });
        const eSet = {};
        eSet[0] = "hi";
        delete Object.prototype[0];
        Object.defineProperty(Object.prototype, "1", {
            configurable: true,
            value: "fixed",
            writable: false,
        });
        const eRoErr = strictErr(() => { "use strict"; const e = {}; e[1] = "no"; });
        delete Object.prototype[1];
        out.push([
            setLog.join(","),
            Object.hasOwn(afterSet, "a"),
            afterSet.b,
            Object.hasOwn(afterRo, "b"),
            afterRoVal,
            roStrict,
            Object.hasOwn(eSet, "0"),
            eRoErr,
        ].join(":"));
        const ne = Object.preventExtensions({});
        const fr = Object.freeze({ a: 1 });
        const se = Object.seal({ a: 1 });
        se["a"] = 9;
        out.push([
            strictErr(() => { "use strict"; ne["a"] = 1; }),
            strictErr(() => { "use strict"; ne[0] = 1; }),
            strictErr(() => { "use strict"; fr["a"] = 2; }),
            strictErr(() => { "use strict"; fr["b"] = 2; }),
            strictErr(() => { "use strict"; fr[0] = 2; }),
            se.a,
            strictErr(() => { "use strict"; se["b"] = 2; }),
            strictErr(() => { "use strict"; se[0] = 2; }),
        ].join(":"));
        const mix = {};
        mix["b"] = 1;
        mix[1] = "one";
        mix["01"] = 2;
        mix[0] = "zero";
        mix["a"] = 3;
        mix["-1"] = 4;
        mix["1.5"] = 5;
        mix["0"] = "ZERO";
        const ro0 = {};
        Object.defineProperty(ro0, "0", { value: 7, writable: false });
        const ro0Err = strictErr(() => { "use strict"; ro0[0] = 8; });
        Object.defineProperty({}, "0", {
            value: 1, writable: true, enumerable: true, configurable: true,
        });
        const b = {};
        b["0"] = 2;
        b[0] = 3;
        const b2 = {};
        b2[1] = 10;
        b2["0"] = 2;
        b2[0] = 3;
        const b3 = {};
        b3["0"] = 4;
        b3[0] = 5;
        out.push([
            Object.keys(mix).join(","),
            mix[0],
            mix["0"],
            ro0[0],
            ro0Err,
            b[0],
            b["0"],
            Object.keys(b).join(","),
            b2[0],
            b2[1],
            Object.keys(b2).join(","),
            b3[0],
            Object.keys(b3).join(","),
        ].join(":"));
        const sym = Symbol("s");
        const symObj = {};
        symObj[sym] = 5;
        symObj[sym] = 6;
        const dict = {};
        for (let i = 0; i < 24; i++) dict["d" + i] = i;
        dict["d0"] = 99;
        const proto = {};
        const child = Object.create(proto);
        const readB = (x) => x.b;
        const beforeP = [readB(child), readB(child)];
        proto["b"] = 123;
        const afterP = readB(child);
        out.push([symObj[sym], dict.d0, dict.d23, beforeP[0] === undefined, afterP].join(":"));
        return out.join("|");
    })()"#;
    let expected = concat!(
        "5:6:A5:B5:0,1,2,3,4,5,6,A,B|",
        "3:10:14:12|",
        "true:77:false:true:42:true|",
        "a=1,0=hi:false:2:false:99:TypeError:false:TypeError|",
        "TypeError:TypeError:TypeError:TypeError:TypeError:9:TypeError:TypeError|",
        "0,1,b,01,a,-1,1.5:ZERO:ZERO:7:TypeError:3:3:0:3:10:0,1:5:0|",
        "6:99:23:true:123",
    );
    assert_eq!(eval(source), expected);
}

#[test]
fn recorded_transition_and_overflow_keyed_writes_preserve_gc_barriers() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            const warm = (o) => { o["a"] = 1; o["b"] = 2; return o; };
            for (let i = 0; i < 12; i++) warm({});
            globalThis.oldInline = {};
            globalThis.oldOverflow = Object.create(null);
            oldOverflow["a"] = 1;
            globalThis.oldElem = {};
            oldElem[0] = "init";
            0
            "#,
        )
        .expect("setup");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    engine
        .eval_script(
            r#"
            (() => {
                const kA = "a", kB = "b";
                oldInline[kA] = { tag: "y1" };
                oldOverflow[kA] = { tag: "y2" };
                oldOverflow[kB] = { tag: "y3" };
                oldElem[0] = "y" + 4;
                oldElem[1] = { tag: "y5" };
            })();
            0
            "#,
        )
        .expect("young writes");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(
                "[oldInline.a.tag, oldOverflow.a.tag, oldOverflow.b.tag, \
                 oldElem[0], oldElem[1].tag].join(':')"
            )
            .expect("after young gc"),
        "y1:y2:y3:y4:y5"
    );
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut crate::DefaultHost);
    vm.heap.complete_sweep();
    assert!(vm.heap.miscounted().is_empty());
}
