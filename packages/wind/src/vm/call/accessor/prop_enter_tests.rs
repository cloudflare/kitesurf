// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::Engine;
use crate::counters::{Event, total};

#[test]
fn own_dictionary_accessors_stay_unmarked_and_preserve_proto_epoch() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var own = { v: 0, get x() { return this.v }, set x(val) { this.v = val } };
             function r(o) { return o.x }
             function w(o, val) { o.x = val }
             for (let i = 0; i < 4; i++) { w(own, i); r(own); }",
        )
        .expect("setup");
    let own_atom = engine.realm_mut().vm.atoms.intern("own");
    let own_id = {
        let vm = &engine.realm().vm;
        let id = vm
            .global_binding(own_atom)
            .expect("own")
            .value
            .as_object()
            .expect("own object");
        assert_eq!(vm.heap.header(id).flags & crate::heap::FLAG_IS_PROTO, 0);
        id
    };
    let (epoch, misses, nested) = {
        let vm = &engine.realm().vm;
        (
            vm.heap.shapes.global_proto_epoch(),
            vm.proto_cache.getter_misses(),
            total(Event::NestedRun),
        )
    };
    let result = engine
        .eval_script(
            "(() => { let sum = 0; for (let i = 0; i < 20; i++) {
                 own.v = i * 2; sum += r(own); w(own, i + 1); sum += own.v;
             } return sum })()",
        )
        .expect("loop");
    assert_eq!(result, "590");
    if !cfg!(feature = "gc_zeal") {
        let vm = &engine.realm().vm;
        assert_eq!(vm.heap.shapes.global_proto_epoch(), epoch);
        assert_eq!(vm.proto_cache.getter_misses(), misses);
        assert_eq!(total(Event::NestedRun) - nested, 1);
        assert_eq!(vm.heap.header(own_id).flags & crate::heap::FLAG_IS_PROTO, 0);
    }
    let result = engine
        .eval_script(
            "(() => {
                 const out = [];
                 Object.defineProperty(own, 'x', {
                     configurable: true,
                     get() { return 500 },
                     set(val) { this.v = val + 100 },
                 });
                 w(own, 7);
                 out.push(String(r(own)), String(own.v));
                 Object.defineProperty(own, 'x', {
                     configurable: true, value: 99, writable: true, enumerable: true,
                 });
                 out.push(String(r(own)));
                 Object.defineProperty(own, 'x', { configurable: true, get() { return 88 } });
                 out.push(String(r(own)));
                 delete own.x;
                 out.push(String(r(own)));
                 return out.join();
             })()",
        )
        .expect("redefine");
    assert_eq!(result, "500,107,99,88,undefined");
}

#[test]
fn accessors_and_proxy_get_work_with_parked_generator() {
    let source = r#"(() => {
        function* seq(n) { let s = 0; for (let i = 1; i <= n; i++) { s += i; yield s } }
        const own = { v: 0, get x() { return this.v }, set x(n) { this.v = n } };
        const proto = { get y() { return this.v }, set y(n) { this.v = n } };
        const inh = Object.create(proto);
        const target = { v: 0 };
        const px = new Proxy(target, { get(t, k) { return t.v } });
        let a = 0;
        for (const v of seq(5)) {
            own.x = v; inh.y = v; target.v = v;
            a += own.x + inh.y + px.a + own.x + inh.y;
        }
        const big = { v: 0, get x() {
            let a0=1,a1=2,a2=3,a3=4,a4=5,a5=6,a6=7,a7=8,a8=9,a9=10;
            let a10=11,a11=12,a12=13,a13=14,a14=15,a15=16,a16=17,a17=18,a18=19,a19=20;
            return (a0+a1+a2+a3+a4+a5+a6+a7+a8+a9+a10+a11+a12+a13+a14+a15+a16+a17+a18+a19)
                - 210 + 42;
        } };
        const bt = { a: 55 };
        const bp = new Proxy(bt, { get(t, k) {
            let b0=1,b1=2,b2=3,b3=4,b4=5,b5=6,b6=7,b7=8,b8=9,b9=10;
            let b10=11,b11=12,b12=13,b13=14,b14=15,b15=16,b16=17,b17=18,b18=19,b19=20;
            return (b0+b1+b2+b3+b4+b5+b6+b7+b8+b9+b10+b11+b12+b13+b14+b15+b16+b17+b18+b19)
                - 210 + t.a;
        } });
        let b = 0;
        for (const v of seq(18)) { b += big.x + bp.a }
        const bad = { get x() { throw 1 } };
        let c = 0;
        for (const v of seq(5)) { try { c += bad.x } catch (e) { c += 10 } }
        return [a, b, c].join();
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("parked generator"),
        "175,1746,50"
    );
}

#[test]
fn async_generator_ctor_bound_and_map_set_proxy_get() {
    let source = r#"(() => {
        const asyncSync = async () => 42;
        const asyncAwait = async () => await 7;
        const genFn = function* () { yield 9 };
        class Ctor {}
        const bound = function () { return "bound" }.bind(null);
        const read = (o) => o.a;
        const tag = (v) => v instanceof Promise ? "Promise"
            : (v && typeof v.next === "function") ? "Gen" : String(v);
        const pSync = new Proxy({}, { get: asyncSync });
        const pAwait = new Proxy({}, { get: asyncAwait });
        const pGen = new Proxy({}, { get: genFn });
        const pCtor = new Proxy({}, { get: Ctor });
        const pBound = new Proxy({}, { get: bound });
        const attempt = (f) => { try { return f() } catch (e) { return e } };
        for (let i = 0; i < 3; i++) {
            attempt(() => read(pSync)); attempt(() => read(pAwait)); attempt(() => read(pGen));
            attempt(() => read(pCtor)); attempt(() => read(pBound));
        }
        const out = [];
        out.push("asyncSync:" + tag(read(pSync)));
        out.push("asyncAwait:" + tag(read(pAwait)));
        const g = read(pGen);
        out.push("gen:" + tag(g) + ":" + g.next().value);
        try { read(pCtor); out.push("ctor:ok") } catch (e) { out.push("ctor:" + e.name) }
        out.push("bound:" + read(pBound));
        const mapTarget = new Map();
        for (let i = 0; i < 10; i++) mapTarget.set(i, i);
        const mapP = new Proxy(mapTarget, { get(t, k) { return k === "size" ? t.size : 55 } });
        const readA = (o) => o.a, readSize = (o) => o.size;
        for (let i = 0; i < 3; i++) { readA(mapP); readSize(mapP) }
        out.push("mapOk:" + [readA(mapP), readSize(mapP)].join());
        const setP = new Proxy(new Set([1, 2]), {
            get(t, k) { return k === "x" ? 66 : undefined },
        });
        const readX = (o) => o.x, readY = (o) => o.y;
        for (let i = 0; i < 3; i++) { readX(setP); readY(setP) }
        out.push("setOk:" + [String(readX(setP)), String(readY(setP))].join());
        const bad = (target) => {
            Object.defineProperty(target, "fixed", {
                value: 1, writable: false, configurable: false,
            });
            Object.defineProperty(target, "noGet", { get: undefined, configurable: false });
            const p = new Proxy(target, { get(t, k) { return k === "fixed" ? 2 : 3 } });
            const readFixed = (o) => o.fixed, readNoGet = (o) => o.noGet;
            const names = [];
            for (const f of [readFixed, readNoGet]) {
                try { f(p); names.push("ok") } catch (e) { names.push(e.name) }
            }
            return names.every((n) => n === "TypeError") ? "TypeError" : names.join("+");
        };
        out.push("mapBad:" + bad(new Map([[1, 2]])));
        out.push("setBad:" + bad(new Set([1, 2])));
        return out.join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("traps"),
        "asyncSync:Promise|asyncAwait:Promise|gen:Gen:9|ctor:TypeError|bound:bound|\
mapOk:55,10|setOk:66,undefined|mapBad:TypeError|setBad:TypeError"
    );
    let getters = r#"(() => {
        const asyncSync = async () => 42;
        const asyncAwait = async () => await 7;
        const makeOwn = (fn) => Object.defineProperty({}, "x", {
            get: fn, configurable: true,
        });
        const makeInh = (fn) => Object.create(Object.defineProperty({}, "x", {
            get: fn, configurable: true,
        }));
        const read = (o) => o.x;
        const ownSync = makeOwn(asyncSync), ownAwait = makeOwn(asyncAwait);
        const inhSync = makeInh(asyncSync), inhAwait = makeInh(asyncAwait);
        for (let i = 0; i < 3; i++) {
            read(ownSync); read(ownAwait); read(inhSync); read(inhAwait);
        }
        const a = read(ownSync), b = read(ownAwait);
        const c = read(inhSync), d = read(inhAwait);
        return [a instanceof Promise, b instanceof Promise, c instanceof Promise,
                d instanceof Promise, typeof a.then === "function",
                typeof b.then === "function"].join();
    })()"#;
    assert_eq!(
        crate::eval_fresh(getters).expect("async getters"),
        "true,true,true,true,true,true"
    );
}

#[test]
fn self_mutating_reentrant_and_stack_overflow_accessors_and_traps() {
    let source = r#"(() => {
        const read = (o) => o.x;
        const del = {};
        Object.defineProperty(del, "x", {
            configurable: true, get() { delete this.x; return "gone" },
        });
        const redef = {};
        Object.defineProperty(redef, "x", {
            configurable: true,
            get() {
                Object.defineProperty(this, "x", {
                    value: "data", writable: true, configurable: true,
                });
                return "redef";
            },
        });
        const part1 = [String(read(del)), String(read(del)),
            String(read(redef)), String(read(redef))].join();
        const p1 = { get x() { return "p1" } }, p2 = { get x() { return "p2" } };
        const o = Object.create(p1);
        const r1 = read(o), r2 = read(o), r3 = read(o);
        Object.setPrototypeOf(o, p2);
        const r4 = read(o), r5 = read(o);
        const part2 = [r1, r2, r3].join() + "->" + [r4, r5].join();
        let n = 0;
        const rec = {};
        Object.defineProperty(rec, "x", {
            configurable: true,
            get() { if (n < 4) { n++; return this.x } return n },
        });
        const part3 = "rec:" + read(rec);
        return [part1, part2, part3].join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("self mutating"),
        "gone,undefined,redef,data|p1,p1,p1->p2,p2|rec:4"
    );
    let overflow = r#"(() => {
        const run = (label, fn, name) => {
            try { fn(); return label + ":ok" }
            catch (e) { return label + ":" + e.name + ":" + String(e.stack).includes(name) }
        };
        function infGet() { return this.x }
        const getObj = {};
        Object.defineProperty(getObj, "x", { configurable: true, get: infGet });
        function infSetFn(v) { this.x = v }
        const setObj = {};
        Object.defineProperty(setObj, "x", { configurable: true, set: infSetFn });
        function trapLoop(t, k, r) { return r.x }
        const p = new Proxy({}, { get: trapLoop });
        return [
            run("get", () => getObj.x, "infGet"),
            run("set", () => { setObj.x = 1 }, "infSetFn"),
            run("proxy", () => p.x, "trapLoop"),
        ].join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(overflow).expect("overflow"),
        "get:RangeError:true|set:RangeError:true|proxy:RangeError:true"
    );
}

#[test]
fn poly_and_mega_accessors_stay_in_loop() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class Base { get x() { return this.v } set x(v) { this.v = v } }
             const make = (i, n) => {
                 const o = new Base();
                 o.v = i;
                 for (let j = 0; j < n; j++) o['k' + j] = j;
                 return o;
             };
             const poly = [make(1, 0), make(2, 1), make(3, 2), make(4, 3)];
             const mega = Array.from({ length: 12 }, (_, idx) => make(idx + 1, idx));
             function runPoly(all) {
                 let s = 0;
                 for (let i = 0; i < all.length; i++) {
                     const o = all[i];
                     o.x = i + 3;
                     s += o.x;
                 }
                 return s;
             }
             function runMega(all) {
                 let s = 0;
                 for (let i = 0; i < all.length; i++) {
                     const o = all[i];
                     o.x = i + 3;
                     s += o.x;
                 }
                 return s;
             }
             runPoly(poly); runPoly(poly); runMega(mega); runMega(mega); 0",
        )
        .expect("setup");
    let nested = total(Event::NestedRun);
    let result = engine
        .eval_script("runPoly(poly) + ',' + runMega(mega)")
        .expect("run");
    assert_eq!(result, "18,102");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::NestedRun) - nested, 1);
    }
}

#[test]
fn proxy_get_direct_entry_and_polymorphic_accessor_site() {
    let source = r#"(() => {
        const t = { a: 1, b: 2 };
        const h = { get(target, key) { return target[key] + 10; } };
        const p = new Proxy(t, h);
        const readA = (x) => x.a;
        let sum = 0;
        for (let i = 0; i < 6; i++) sum += readA(p);
        h.get = (target, key) => target[key] + 100;
        const afterSwap = readA(p);
        delete h.get;
        const afterDel = readA(p);
        const proto = { get k() { return 50; } };
        const plain = Object.create(proto);
        const np = new Proxy({ k: 7 }, { get(target, key) { return target[key] * 3; } });
        np.other = 1;
        const readK = (x) => x.k;
        const poly = [readK(plain), readK(plain), readK(np), readK(plain), readK(np)].join(",");
        const ft = { x: 1 };
        const fp = new Proxy(ft, { get(target, key) { Object.freeze(target); return 999; } });
        let freezeErr = "";
        try { void fp.x; } catch (e) { freezeErr = e.name; }
        const nct = {};
        Object.defineProperty(nct, "x", { value: 4, writable: false, configurable: false });
        const ncp = new Proxy(nct, { get(target, key) { return key === "x" ? 4 : 0; } });
        const ncOk = ncp.x;
        const rev = Proxy.revocable({ a: 1 }, { get(target, key) { return target[key]; } });
        const beforeRev = readA(rev.proxy);
        rev.revoke();
        let revErr = "";
        try { readA(rev.proxy); } catch (e) { revErr = e.name; }
        const bigT = { p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8, p9: 9 };
        const bigP = new Proxy(bigT, { get(target, key) { return target[key]; } });
        const bigOut = bigP.p0 + ":" + bigP.p9;
        return [sum, afterSwap, afterDel, poly, freezeErr, ncOk, beforeRev, revErr, bigOut]
            .join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("proxy_get"),
        "66|101|1|50,50,21,50,21|TypeError|4|1|TypeError|0:9"
    );
}

#[test]
fn multi_instance_own_dict_accessors_avoid_miss_thrashing() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "const make = (init) => {
                 const o = { v: init };
                 Object.defineProperty(o, 'x', {
                     configurable: true,
                     get() { return this.v * 2; },
                     set(val) { this.v = val + 1; },
                 });
                 return o;
             };
             var objs = [make(1), make(2), make(3), make(4), make(5), make(6)];
             function r(o) { return o.x; }
             function w(o, val) { o.x = val; }
             function runDictLoop() {
                 let sum = 0;
                 for (let round = 0; round < 10; round++) {
                     for (let i = 0; i < objs.length; i++) {
                         w(objs[i], round + i);
                         sum += r(objs[i]);
                     }
                 }
                 return sum;
             }
             runDictLoop(); runDictLoop(); 0",
        )
        .expect("setup");
    let (misses, read_misses, write_misses, nested) = (
        engine.realm().vm.proto_cache.getter_misses(),
        total(Event::ReadMiss),
        total(Event::WriteMiss),
        total(Event::NestedRun),
    );
    assert_eq!(engine.eval_script("runDictLoop()").expect("loop"), "960");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(engine.realm().vm.proto_cache.getter_misses(), misses);
        assert_eq!(total(Event::ReadMiss), read_misses);
        assert_eq!(total(Event::WriteMiss), write_misses);
        assert_eq!(total(Event::NestedRun) - nested, 1);
    }
    let updated = engine
        .eval_script(
            "(() => {
                 Object.defineProperty(objs[2], 'x', {
                     configurable: true,
                     get() { return 500; },
                     set(v) { this.v = v + 100; },
                 });
                 Object.defineProperty(objs[3], 'x', {
                     configurable: true, writable: true, value: 77,
                 });
                 delete objs[4].x;
                 w(objs[2], 7);
                 return [r(objs[2]), objs[2].v, r(objs[3]), String(r(objs[4]))].join();
             })()",
        )
        .expect("redefine");
    assert_eq!(updated, "500,107,77,undefined");
}

#[test]
fn polymorphic_accessors_with_four_shapes_and_mixed_data_stay_fast() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class Base { get x() { return this.v + 1; } set x(v) { this.v = v * 2; } }
             const a0 = new Base(); a0.v = 1;
             const a1 = new Base(); a1.v = 2; a1.p1 = 1;
             const a2 = new Base(); a2.v = 3; a2.p1 = 1; a2.p2 = 2;
             const a3 = new Base(); a3.v = 4; a3.p1 = 1; a3.p2 = 2; a3.p3 = 3;
             var poly4 = [a0, a1, a2, a3];
             function run4(list) {
                 let s = 0;
                 for (let i = 0; i < list.length; i++) {
                     list[i].x = i + 5;
                     s += list[i].x;
                 }
                 return s;
             }
             run4(poly4); run4(poly4); 0",
        )
        .expect("setup");
    let (misses, read_misses, write_misses, nested) = (
        engine.realm().vm.proto_cache.getter_misses(),
        total(Event::ReadMiss),
        total(Event::WriteMiss),
        total(Event::NestedRun),
    );
    assert_eq!(engine.eval_script("run4(poly4)").expect("run4"), "56");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(engine.realm().vm.proto_cache.getter_misses(), misses);
        assert_eq!(total(Event::ReadMiss), read_misses);
        assert_eq!(total(Event::WriteMiss), write_misses);
        assert_eq!(total(Event::NestedRun) - nested, 1);
    }
    let mixed = r#"(() => {
        const dAcc = { v: 10 };
        Object.defineProperty(dAcc, "k", {
            configurable: true,
            get() { return this.v; },
            set(val) { this.v = val + 3; },
        });
        const dData = { k: 20, drop: 1 };
        delete dData.drop;
        const ownData = { k: 30 };
        const protoAcc = Object.create({
            get k() { return this.v + 5; },
            set k(val) { this.v = val; },
        });
        protoAcc.v = 40;
        const list = [dAcc, dData, ownData, protoAcc];
        const readMix = (xs) => {
            let s = 0;
            for (let i = 0; i < xs.length; i++) s += xs[i].k;
            return s;
        };
        const writeMix = (xs, n) => {
            for (let i = 0; i < xs.length; i++) xs[i].k = n + i;
        };
        for (let r = 0; r < 3; r++) { writeMix(list, r * 10); readMix(list); }
        writeMix(list, 100);
        const mixSum = readMix(list);
        const pData = { m: 10 };
        const pAcc = { get m() { return 20; } };
        const e1 = Object.create(pData);
        const e2 = Object.create(pAcc);
        const readM = (o) => o.m;
        let dualSum = 0;
        for (let i = 0; i < 6; i++) dualSum += readM(e1) + readM(e2);
        return mixSum + "," + dualSum;
    })()"#;
    assert_eq!(crate::eval_fresh(mixed).expect("mixed"), "414,180");
}

#[test]
fn getters_table_two_way_coexistence_and_redefinition() {
    let source = r#"(() => {
        const protos = [];
        const kids = [];
        for (let k = 0; k < 32; k++) {
            const p = {};
            Object.defineProperty(p, "x", {
                configurable: true,
                get() { return this.id + k; },
                set(v) { this.id = v * 2; },
            });
            protos.push(p);
            const c = Object.create(p);
            c.id = k;
            kids.push(c);
        }
        const read = (o) => o.x;
        const write = (o, v) => { o.x = v; };
        const sweep = (n) => {
            let s = 0;
            for (let i = 0; i < kids.length; i++) {
                write(kids[i], n + i);
                s += read(kids[i]);
            }
            return s;
        };
        sweep(1);
        sweep(2);
        const before = sweep(3);
        Object.defineProperty(protos[5], "x", {
            configurable: true,
            get() { return 1000; },
            set(v) { this.id = v; },
        });
        write(kids[5], 9);
        return before + "|" + [read(kids[5]), kids[5].id, read(kids[6])].join();
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("two-way"),
        "1680|1000,9,24"
    );
}

#[test]
fn non_ordinary_global_and_dict_inherited_accessor_edge_cases() {
    let source = r#"(() => {
        let gBacking = 0;
        Object.defineProperty(globalThis, "gAcc", {
            configurable: true,
            get() { return gBacking + 1; },
            set(v) { gBacking = v * 3; },
        });
        const readG = (o) => o.gAcc;
        const writeG = (o, v) => { o.gAcc = v; };
        for (let i = 0; i < 4; i++) { writeG(globalThis, i + 1); readG(globalThis); }
        writeG(globalThis, 10);
        const gRes = readG(globalThis);
        delete globalThis.gAcc;
        Object.defineProperty(Array.prototype, "arrAcc", {
            configurable: true,
            get() { return this.length * 10; },
            set(v) { this.push(v); },
        });
        const ord = Object.create({
            get arrAcc() { return this.n; },
            set arrAcc(v) { this.n = v; },
        });
        ord.n = 5;
        const arr = [1, 2];
        const rArr = (o) => o.arrAcc;
        const wArr = (o, v) => { o.arrAcc = v; };
        for (let i = 0; i < 3; i++) {
            wArr(ord, i); rArr(ord); wArr(arr, i); rArr(arr);
        }
        const arrRes = rArr(ord) + "/" + rArr(arr);
        delete Array.prototype.arrAcc;
        const inhProto = { get inh() { return this.v + 7; } };
        const dictInh = Object.create(inhProto);
        dictInh.v = 5;
        Object.defineProperty(dictInh, "other", { configurable: true, get() { return 1; } });
        const rInh = (o) => o.inh;
        let inhSum = 0;
        for (let i = 0; i < 5; i++) inhSum += rInh(dictInh);
        const rProto = (o) => o.__proto__;
        const protoOk = [rProto(dictInh) === inhProto, rProto(dictInh) === inhProto].join();
        let setLog = 0;
        const px = new Proxy({ a: 0 }, {
            set(t, k, v) { setLog += v; t[k] = v; return true; },
        });
        const wPx = (o, v) => { o.a = v; };
        for (let i = 1; i <= 4; i++) wPx(px, i);
        return [gRes, arrRes, inhSum, protoOk, setLog].join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("edge cases"),
        "31|2/50|60|true,true|10"
    );
}

#[test]
fn call_method_ic_getters_and_proxy_traps_in_loop() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"var proto = {
                get m() { return function(a, b) { return this.v + a + b } },
                get nat() { return Math.max },
                get bnd() { return function(x) { return this.v + x }.bind({ v: 100 }) },
                get fin() {
                    try { return 999 } finally {
                        return function(x) { return this.v * x }
                    }
                },
                get bad() { return 42 },
                get boom() { throw new RangeError("get-boom") },
                get rec() {
                    return function(n) { return n <= 0 ? 0 : n + this.rec(n - 1) }
                },
            };
            var o = Object.create(proto);
            o.v = 10;
            var own = { v: 20, get m() { return function(a) { return this.v + a } } };
            var px = new Proxy({ v: 30 }, { get(t, k) {
                return k === "m" ? function(a) { return t.v + a } : t[k]
            } });
            var badTarget = {};
            Object.defineProperty(badTarget, "fixed", {
                value: 1, writable: false, configurable: false,
            });
            var badPx = new Proxy(badTarget, { get(t, k) {
                return k === "fixed" ? 2 : t[k]
            } });
            class Priv {
                #v = 7;
                get #m() { return (x) => this.#v + x }
                run(x) { return this.#m(x) }
            }
            var priv = new Priv();
            var wide = eval('(o) => { let ' + Array.from({ length: 270 },
                (_, i) => 'v' + i + ' = ' + i).join()
                + '; return o.m(v1, v269) + v268 }');
            function runLoop(n) {
                let s = 0;
                for (let i = 0; i < n; i++) s += o.m(1, 2) + own.m(3) + px.m(4);
                return s;
            }
            runLoop(4);"#,
        )
        .expect("setup");
    let nested = total(Event::NestedRun);
    let result = engine.eval_script("runLoop(10)").expect("loop");
    assert_eq!(result, "700");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::NestedRun) - nested, 1);
    }
    let result = engine
        .eval_script(
            r#"(() => {
                const out = [];
                out.push(String(o.m(2, 3)));
                out.push(String(own.m(4)));
                out.push(String(px.m(5)));
                out.push(String(o.nat(4, 9)));
                out.push(String(o.bnd(7)));
                out.push(String(o.fin(3)));
                out.push(String(o.rec(3)));
                out.push(String(priv.run(2)));
                try { o.bad() } catch (e) { out.push(e.name) }
                try { o.boom() } catch (e) { out.push(e.name + ":" + e.message) }
                try { badPx.fixed() } catch (e) { out.push("inv:" + e.name) }
                out.push(String(wide(o)));
                {
                    const o = {};
                    Object.defineProperty(o, "x", {
                        configurable: true, get: async function() {},
                    });
                    try { o.x() } catch (e) { out.push(String(e)) }
                }
                {
                    const o = {};
                    Object.defineProperty(o, "x", {
                        configurable: true, get: function*() {},
                    });
                    try { o.x() } catch (e) { out.push(String(e)) }
                }
                return out.join("|");
            })()"#,
        )
        .expect("edge cases");
    assert_eq!(
        result,
        "15|24|35|9|107|30|6|9|TypeError|RangeError:get-boom|\
inv:TypeError|548|TypeError: o.x is not a function|\
TypeError: o.x is not a function"
    );
}

#[test]
fn reflect_get_getters_in_loop_and_guards() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"const sym = Symbol("s");
            const proto = {
                get x() { return this.v + 1 },
                get [sym]() { return this.v + 2 },
                get sloppy() {
                    return typeof this + ":" + (this === globalThis ? "G" : String(this))
                },
                get strict() { "use strict"; return typeof this + ":" + String(this) },
                set onlySet(v) {},
                get boom() { throw new TypeError("rg-boom") },
            };
            const o = Object.create(proto);
            o.v = 10;
            const own = { v: 20, get y() { return this.v + 5 } };
            const recv = { v: 50 };
            const map = new Map([[1, 2]]);
            const pTarget = new Proxy({ get x() { return 77 } }, {});
            const pProto = new Proxy({ get x() { return 88 } }, {});
            const arr = [11, 22];
            Object.defineProperty(arr, "g", { get() { return this[0] + this[1] + 69 } });
            function runReflect(n) {
                let s = 0;
                for (let i = 0; i < n; i++) {
                    s += Reflect.get(o, "x") + Reflect.get(o, sym)
                        + Reflect.get(own, "y") + Reflect.get(o, "x", recv);
                }
                return s;
            }
            runReflect(4);"#,
        )
        .expect("setup");
    let nested = total(Event::NestedRun);
    let result = engine.eval_script("runReflect(10)").expect("loop");
    assert_eq!(result, "990");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::NestedRun) - nested, 1);
    }
    let result = engine
        .eval_script(
            r#"(() => {
                const out = [];
                out.push(String(Reflect.get(o, "x")));
                out.push(String(Reflect.get(o, sym)));
                out.push(String(Reflect.get(own, "y")));
                out.push(String(Reflect.get(o, "x", recv)));
                out.push(Reflect.get(o, "sloppy", 42));
                out.push(Reflect.get(o, "sloppy", null));
                out.push(Reflect.get(o, "strict", 42));
                out.push(Reflect.get(o, "strict", null));
                out.push(String(Reflect.get(o, "onlySet")));
                out.push(String(Reflect.get(map, "size")));
                out.push(String(Reflect.get(pTarget, "x")));
                out.push(String(Reflect.get(Object.create(pProto), "x")));
                out.push(String(Reflect.get(arr, "0")));
                out.push(String(Reflect.get(arr, "g")));
                try { Reflect.get(o, "boom") } catch (e) {
                    out.push(e.name + ":" + e.message)
                }
                try { Reflect.get(map, "size", {}) } catch (e) {
                    out.push("brand:" + e.name)
                }
                Object.defineProperty(proto, "x", { configurable: true, value: 999 });
                out.push(String(Reflect.get(o, "x")));
                delete proto.x;
                out.push(String(Reflect.get(o, "x")));
                return out.join("|");
            })()"#,
        )
        .expect("guards");
    assert_eq!(
        result,
        "11|12|25|51|object:42|object:G|number:42|object:null|undefined|1|77|88|\
11|102|TypeError:rg-boom|brand:TypeError|999|undefined"
    );
}

#[test]
fn megamorphic_find_by_name_sentinel_and_invalidation() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"const proto = { get x() { return this.v * 2 } };
            const objs = Array.from({ length: 12 }, (_, i) => {
                const o = Object.create(proto);
                o.v = i + 1;
                for (let j = 0; j < i; j++) o["k" + j] = j;
                return o;
            });
            function sum(all) {
                let s = 0;
                for (let i = 0; i < all.length; i++) s += all[i].x;
                return s;
            }
            sum(objs); sum(objs);"#,
        )
        .expect("setup");
    let nested = total(Event::NestedRun);
    let result = engine.eval_script("sum(objs)").expect("sum");
    assert_eq!(result, "156");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::NestedRun) - nested, 1);
    }
    let result = engine
        .eval_script(
            r#"(() => {
                const out = [];
                out.push(String(sum(objs)));
                objs[3].x = 500;
                out.push(String(objs[3].x));
                Object.defineProperty(objs[4], "x", {
                    value: 600, writable: true, configurable: true,
                });
                out.push(String(objs[4].x));
                Object.defineProperty(proto, "x", {
                    configurable: true, value: 7, writable: true,
                });
                out.push(String(objs[3].x));
                out.push(String(objs[4].x));
                Object.defineProperty(proto, "x", {
                    configurable: true, get() { return this.v + 100 },
                });
                out.push(String(objs[0].x));
                out.push(String(objs[4].x));
                delete proto.x;
                out.push(String(objs[3].x));
                const dict = {};
                for (let i = 0; i < 40; i++) dict["d" + i] = i;
                for (let i = 0; i < 40; i++) delete dict["d" + i];
                dict.x = 33;
                const nullProto = Object.create(null);
                nullProto.x = 44;
                const proxy = new Proxy({ x: 56 }, {});
                const readX = (o) => o.x;
                for (let i = 0; i < 12; i++) readX(objs[i]);
                out.push(String(readX(dict)));
                out.push(String(readX(nullProto)));
                out.push(String(readX(proxy)));
                function namedFn() {}
                out.push(namedFn.name);
                out.push(String(new String("hi")[0]));
                return out.join("|");
            })()"#,
        )
        .expect("invalidation");
    assert_eq!(
        result,
        "156|8|600|7|600|101|600|undefined|33|44|56|namedFn|h"
    );
}

#[test]
fn push_closure_fast_natives_and_function_call_apply() {
    let source = r#"(() => {
        const obj = { v: 100, own: 1 };
        function add(a, b = 0) { return this.v + a + b }
        function strictThis(x) {
            "use strict";
            return typeof this + ":" + String(this) + ":" + x;
        }
        function sloppyThis(x) {
            return typeof this + ":" + (this === globalThis ? "G" : String(this))
                + ":" + x;
        }
        const bound = function(x) { return this.v + x }.bind({ v: 15 });
        class C { constructor(x) { this.x = x } }
        const out = [];
        out.push(String(add.call(obj, 2, 3)));
        out.push(String(add.call(obj, 2)));
        out.push(String(add.call(obj)));
        out.push(String(add.call(obj, 2, 3, 99)));
        out.push(strictThis.call(42, 1));
        out.push(strictThis.call(null, 2));
        out.push(sloppyThis.call(42, 3));
        out.push(sloppyThis.call(null, 4));
        out.push(String(Object.prototype.hasOwnProperty.call(obj, "own")));
        out.push(String(Object.prototype.hasOwnProperty.call(obj, "missing")));
        out.push(String(add.apply(obj, [4, 5])));
        out.push(String(bound(7)));
        out.push(String(Math.max(3, 8)));
        out.push(String(new C(9).x));
        try { C(9) } catch (e) { out.push(e.name) }
        return out.join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("call fast paths"),
        "105|102|NaN|105|number:42:1|object:null:2|object:42:3|object:G:4|\
true|false|109|22|8|9|TypeError"
    );
}

#[test]
fn forwarding_proxy_get_fast_path_covers_fresh_closures_mutations_and_revocation() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            function readA(p) { return p.a; }
            function runFresh(n) {
                let sum = 0;
                for (let i = 0; i < n; i++) {
                    const p1 = new Proxy({ a: i }, { get: (t, k) => t[k] });
                    const p2 = new Proxy({ a: i + 1 }, {});
                    for (let j = 0; j < 4; j++) sum += readA(p1) + readA(p2);
                }
                return sum;
            }
            runFresh(3);
            "#,
        )
        .expect("setup");
    let before = total(Event::NestedRun);
    assert_eq!(engine.eval_script("runFresh(20)").expect("loop"), "1600");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::NestedRun) - before, 1);
    }
    let edges = engine
        .eval_script(
            r#"(() => {
                const out = [];
                const h = { get: (t, k) => t[k] };
                const p = new Proxy({ a: 7 }, h);
                out.push(String(readA(p)));
                h.get = (t, k) => t[k] * 10;
                out.push(String(readA(p)));
                h.get = (t, k) => { let x = 1; return t[k] + x; };
                out.push(String(readA(p)));
                h.get = undefined;
                out.push(String(readA(p)));
                const rev = Proxy.revocable({ a: 9 }, { get: (t, k) => t[k] });
                out.push(String(readA(rev.proxy)));
                rev.revoke();
                try { readA(rev.proxy); out.push("ok"); } catch (e) { out.push(e.name); }
                const nc = Object.defineProperty({}, "a", {
                    value: 11, writable: false, configurable: false,
                });
                out.push(String(readA(new Proxy(nc, { get: (t, k) => t[k] }))));
                const ownGet = { get a() { return 13; } };
                out.push(String(readA(new Proxy(ownGet, { get: (t, k) => t[k] }))));
                const inh = Object.create({ a: 17 });
                out.push(String(readA(new Proxy(inh, { get: (t, k) => t[k] }))));
                const ov = { p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8, a: 19 };
                out.push(String(readA(new Proxy(ov, { get: (t, k) => t[k] }))));
                out.push(String(readA(new Proxy({}, { get: (t, k) => t[k] }))));
                const shared = (t, k) => t[k];
                out.push(String(readA(new Proxy({ a: 23 }, { get: shared }))));
                const obj = {};
                Object.defineProperty(obj, "x", { get: shared });
                try { void obj.x; out.push("ok"); } catch (e) { out.push(e.name); }
                return out.join("|");
            })()"#,
        )
        .expect("edges");
    assert_eq!(
        edges,
        "7|70|8|7|9|TypeError|11|13|17|19|undefined|23|TypeError"
    );
}

#[test]
fn reflect_get_collection_fast_path_covers_set_map_size_shadowing_and_receiver_errors() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            const s = new Set([10, 20]);
            const m = new Map([["k", 5], ["q", 6], ["r", 7]]);
            function hot(n) {
                let sum = 0;
                for (let i = 0; i < n; i++) {
                    const sf = Reflect.get(s, "forEach", s);
                    const mg = Reflect.get(m, "get", m);
                    sum += Reflect.get(s, "size", s) + Reflect.get(m, "size", m)
                        + (typeof sf === "function" ? 1 : 0)
                        + (typeof mg === "function" ? 1 : 0);
                }
                return sum;
            }
            hot(3);
            "#,
        )
        .expect("setup");
    let before = total(Event::NestedRun);
    assert_eq!(engine.eval_script("hot(25)").expect("loop"), "175");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::NestedRun) - before, 1);
    }
    let edges = engine
        .eval_script(
            r#"(() => {
                const out = [];
                s.extra = 42;
                out.push(String(Reflect.get(s, "extra", s)));
                Object.defineProperty(s, "size", { value: 99, configurable: true });
                out.push(String(Reflect.get(s, "size", s)));
                delete s.size;
                out.push(String(Reflect.get(s, "size", s)));
                const desc = Object.getOwnPropertyDescriptor(Set.prototype, "size");
                Object.defineProperty(Set.prototype, "size", {
                    get() { return 777; }, configurable: true,
                });
                out.push(String(Reflect.get(s, "size", s)));
                Object.defineProperty(Set.prototype, "size", desc);
                out.push(String(Reflect.get(s, "size", s)));
                try {
                    Reflect.get(s, "size", new Proxy(s, {}));
                    out.push("ok");
                } catch (e) {
                    out.push(e.name);
                }
                return out.join("|");
            })()"#,
        )
        .expect("edges");
    assert_eq!(edges, "42|99|2|777|2|TypeError");
}
