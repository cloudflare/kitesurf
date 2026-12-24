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
