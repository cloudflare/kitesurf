// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use crate::Engine;
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::FUEL_EXHAUSTED_MESSAGE;

fn eval_attempt(source: &str) -> String {
    let wrapped = format!(
        "(() => {{ const attempt = (f) => {{ try {{ f(); return 'ok'; }} \
         catch (e) {{ return e.name; }} }}; {source} }})()"
    );
    crate::eval_fresh(&wrapped).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn array_subclass_args_species_prototype_and_reflect() {
    let actual = eval_attempt(
        r#"
        class List extends Array {}
        let ok = true;
        for (let i = 0; i < 12; i++) {
            const a = new List();
            ok = ok && Array.isArray(a) && a instanceof List &&
                a instanceof Array &&
                Object.getPrototypeOf(a) === List.prototype && a.length === 0;
        }
        const a4 = new List(4);
        const a0 = new List(0);
        const aNegZero = new List(-0);
        const aStr = new List("hi");
        const a3 = new List(1, 2, 3);
        const aBig = new List(2147483648);
        const rNeg = attempt(() => new List(-1));
        const rFrac = attempt(() => new List(1.5));
        const rNaN = attempt(() => new List(NaN));
        const doubled = a3.map((x) => x * 2);
        const speciesOk = doubled instanceof List &&
            doubled.join(",") === "2,4,6";
        const savedSpecies = Object.getOwnPropertyDescriptor(Array, Symbol.species);
        Object.defineProperty(Array, Symbol.species, {
            value: Array,
            configurable: true,
        });
        const aSp = new List(2, 3);
        const mSp = aSp.map((x) => x);
        const speciesReplaced = aSp instanceof List && !(mSp instanceof List) &&
            mSp instanceof Array && mSp.join(",") === "2,3";
        Object.defineProperty(Array, Symbol.species, savedSpecies);
        List.prototype.tag = "v1";
        const tag1 = new List().tag;
        List.prototype.tag = "v2";
        const tag2 = new List().tag;
        function Custom() {}
        const cp = { tag: "cp" };
        Custom.prototype = cp;
        const r1 = Reflect.construct(List, [1, 2], Custom);
        const r1Ok = Array.isArray(r1) && Object.getPrototypeOf(r1) === cp &&
            r1.length === 2 && r1[0] === 1 && r1[1] === 2;
        const r2 = Reflect.construct(Array, [3], Custom);
        const r2Ok = Array.isArray(r2) && Object.getPrototypeOf(r2) === cp &&
            r2.length === 3 && !(0 in r2);
        Custom.prototype = 42;
        const r3 = Reflect.construct(List, [1], Custom);
        const r4 = Reflect.construct(Array, [2], Custom);
        const fallbackOk = Array.isArray(r3) &&
            Object.getPrototypeOf(r3) === Array.prototype && r3.length === 1 &&
            Array.isArray(r4) && Object.getPrototypeOf(r4) === Array.prototype &&
            r4.length === 2;
        const log = [];
        const ProxyNT = new Proxy(function () {}, {
            get(target, key, receiver) {
                if (key === "prototype") {
                    log.push("proto");
                    return Array.prototype;
                }
                return Reflect.get(target, key, receiver);
            },
        });
        const proxyResult = attempt(() => Reflect.construct(List, [-1], ProxyNT));
        const proxyOut = log.join(",") + "," + proxyResult;
        return [
            ok,
            a4.length === 4 && !(0 in a4),
            a0.length === 0 && aNegZero.length === 0,
            aStr.length === 1 && aStr[0] === "hi",
            a3.join(",") === "1,2,3",
            aBig.length === 2147483648,
            rNeg,
            rFrac,
            rNaN,
            speciesOk,
            speciesReplaced,
            tag1 + ":" + tag2,
            r1Ok,
            r2Ok,
            fallbackOk,
            proxyOut,
        ].join("|");
    "#,
    );
    assert_eq!(
        actual,
        "true|true|true|true|true|true|RangeError|RangeError|RangeError|\
        true|true|v1:v2|true|true|true|proto,RangeError"
    );
}

#[test]
fn builtin_subclasses_map_set_error_promise_and_object() {
    let actual = eval_attempt(
        r#"
        let mapSetCalls = 0;
        class MyMap extends Map {
            set(k, v) { mapSetCalls++; return super.set(k, v); }
        }
        let setAddCalls = 0;
        class MySet extends Set {
            add(v) { setAddCalls++; return super.add(v); }
        }
        class MyErr extends Error {}
        class ErrExp extends Error {
            constructor(m) { super(m); this.name = "Err"; }
        }
        class MyObj extends Object {}
        let warmOk = true;
        for (let i = 0; i < 12; i++) {
            const m = new MyMap();
            const s = new MySet();
            const e = new MyErr("w" + i);
            const x = new ErrExp("e" + i);
            const o = new MyObj();
            warmOk = warmOk && m instanceof MyMap && s instanceof MySet &&
                e instanceof MyErr && e.message === "w" + i &&
                x instanceof ErrExp && x.name === "Err" &&
                x.message === "e" + i && o instanceof MyObj;
        }
        mapSetCalls = 0;
        setAddCalls = 0;
        new MyMap(); new MyMap(null); new MyMap(undefined);
        new MySet(); new MySet(null); new MySet(undefined);
        const emptyCounts = mapSetCalls + ":" + setAddCalls;
        mapSetCalls = 0;
        const mM = new MyMap([["a", 1], ["b", 2]]);
        const mapOk = mM instanceof MyMap && mM.get("a") === 1 &&
            mM.get("b") === 2 && mM.size === 2 && mapSetCalls === 2;
        class MyMapExp extends MyMap {
            constructor(it) { super(it); }
        }
        mapSetCalls = 0;
        const mE = new MyMapExp([["c", 3]]);
        const mapExpOk = mE instanceof MyMapExp && mE.get("c") === 3 &&
            mE.size === 1 && mapSetCalls === 1;
        setAddCalls = 0;
        const sM = new MySet([10, 20]);
        const setOk = sM instanceof MySet && sM.has(10) && sM.has(20) &&
            sM.size === 2 && setAddCalls === 2;
        class MySetExp extends MySet {
            constructor(it) { super(it); }
        }
        setAddCalls = 0;
        const sE = new MySetExp([30]);
        const setExpOk = sE instanceof MySetExp && sE.has(30) &&
            sE.size === 1 && setAddCalls === 1;
        const e0 = new MyErr();
        const eu = new MyErr(undefined);
        const errorNoMessage =
            !Object.prototype.hasOwnProperty.call(e0, "message") &&
            !Object.prototype.hasOwnProperty.call(eu, "message") &&
            e0.message === "" && eu.message === "";
        const eNum = new MyErr(123);
        const errorNumber = eNum.message === "123";
        const eC = new MyErr("m", { cause: 7 });
        const errorCause = eC.cause === 7 && eC instanceof MyErr;
        const errorStackIsError = typeof e0.stack === "string" &&
            Error.isError(e0) && Error.isError(eC);
        class MyPromise extends Promise {}
        let innerProtoOk = false;
        const p = new MyPromise((resolve) => {
            const inner = new Promise((r) => r(1));
            innerProtoOk = Object.getPrototypeOf(inner) === Promise.prototype;
            resolve(7);
        });
        const promiseOk = p instanceof MyPromise &&
            Object.getPrototypeOf(p) === MyPromise.prototype && innerProtoOk;
        class MyPromiseExp extends Promise {
            constructor(exec) { super(exec); }
        }
        const pe = new MyPromiseExp((r) => r(1));
        const promiseExpOk = pe instanceof MyPromiseExp &&
            Object.getPrototypeOf(pe) === MyPromiseExp.prototype;
        const badPromise = attempt(() => new MyPromise(123));
        let proxyGets = 0;
        const ProxyNT = new Proxy(function () {}, {
            get(target, key, receiver) {
                if (key === "prototype") {
                    proxyGets++;
                    return Promise.prototype;
                }
                return Reflect.get(target, key, receiver);
            },
        });
        const badProxy = attempt(() =>
            Reflect.construct(MyPromiseExp, [123], ProxyNT));
        const proxyOk = badProxy === "TypeError" && proxyGets === 0;
        const src = { a: 1 };
        const obj = new MyObj(src);
        const objOk = obj !== src && obj instanceof MyObj &&
            Object.getPrototypeOf(obj) === MyObj.prototype;
        return [
            warmOk,
            emptyCounts,
            mapOk,
            mapExpOk,
            setOk,
            setExpOk,
            errorNoMessage,
            errorNumber,
            errorCause,
            errorStackIsError,
            promiseOk,
            promiseExpOk,
            badPromise,
            badProxy,
            objOk,
        ].join("|");
    "#,
    );
    assert_eq!(
        actual,
        "true|0:0|true|true|true|true|true|true|true|true|true|true|\
        TypeError|TypeError|true"
    );
}

#[test]
fn builtin_subclass_set_prototype_of_single_multi_hop_and_dict() {
    let actual = eval_attempt(
        r#"
        class L1 extends Array {}
        for (let i = 0; i < 12; i++) new L1();
        Object.setPrototypeOf(L1, Map);
        const m1 = new L1();
        const singleOk = !Array.isArray(m1) &&
            Object.getPrototypeOf(m1) === L1.prototype &&
            (Map.prototype.set.call(m1, "a", 1),
             Map.prototype.get.call(m1, "a") === 1);
        class Mid extends Array {}
        class Sub extends Mid {}
        for (let i = 0; i < 12; i++) new Sub();
        Object.setPrototypeOf(Mid, Set);
        const s1 = new Sub();
        const multiOk = !Array.isArray(s1) &&
            Object.getPrototypeOf(s1) === Sub.prototype &&
            (Set.prototype.add.call(s1, 7), Set.prototype.has.call(s1, 7));
        class DictL extends Array {}
        for (let i = 0; i < 40; i++) DictL["k" + i] = i;
        for (let i = 0; i < 12; i++) new DictL();
        Object.setPrototypeOf(DictL, Map);
        const d1 = new DictL();
        const dictOk = !Array.isArray(d1) &&
            (Map.prototype.set.call(d1, "d", 9),
             Map.prototype.get.call(d1, "d") === 9);
        return [singleOk, multiOk, dictOk].join("|");
    "#,
    );
    assert_eq!(actual, "true|true|true");
}

#[test]
fn builtin_subclass_gc_eviction_clone_collisions_and_fuel() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class List extends Array {}
             class MyMap extends Map {}
             class MySet extends Set {}
             class MyErr extends Error {}
             class MyPromise extends Promise {}
             for (let i = 0; i < 12; i++) {
                 new List();
                 new MyMap();
                 new MySet();
                 new MyErr('x');
                 new MyPromise((r) => r(1));
             } 0",
        )
        .expect("warm subclasses");

    let mut cloned = engine.realm().vm.clone();
    let cloned_ok = cloned
        .eval_source(
            "(() => {
                 const l = new List();
                 const m = new MyMap();
                 const s = new MySet();
                 const e = new MyErr('x');
                 const p = new MyPromise((r) => r(1));
                 Map.prototype.set.call(m, 'k', 1);
                 Set.prototype.add.call(s, 1);
                 return Array.isArray(l) &&
                     Object.getPrototypeOf(l) === List.prototype &&
                     m instanceof MyMap &&
                     Object.getPrototypeOf(m) === MyMap.prototype &&
                     Map.prototype.get.call(m, 'k') === 1 &&
                     s instanceof MySet &&
                     Object.getPrototypeOf(s) === MySet.prototype &&
                     Set.prototype.has.call(s, 1) &&
                     e instanceof MyErr &&
                     Object.getPrototypeOf(e) === MyErr.prototype &&
                     Error.isError(e) && e.message === 'x' &&
                     p instanceof MyPromise &&
                     Object.getPrototypeOf(p) === MyPromise.prototype &&
                     Object.prototype.toString.call(p) === '[object Promise]';
             })()",
            &mut crate::DefaultHost,
        )
        .expect("cloned eval");
    assert_eq!(cloned_ok, Value::TRUE);

    engine.realm_mut().vm.chunks.note_eviction();
    assert_eq!(
        engine
            .eval_script(
                "(() => {
                     const l = new List();
                     return Array.isArray(l) &&
                         Object.getPrototypeOf(l) === List.prototype;
                 })()",
            )
            .expect("eviction"),
        "true"
    );

    for round in 0..40 {
        let base = ["Array", "Map", "Set", "Error"][round % 4];
        let check = match base {
            "Array" => "Array.isArray(x)",
            "Map" => "!Array.isArray(x) && Map.prototype.get.call(x, 'k') === 1",
            "Set" => "!Array.isArray(x) && Set.prototype.has.call(x, 1)",
            _ => "!Array.isArray(x) && Error.isError(x) && x.message === ''",
        };
        let mutate = match base {
            "Map" => "Map.prototype.set.call(x, 'k', 1);",
            "Set" => "Set.prototype.add.call(x, 1);",
            _ => "",
        };
        let script = format!(
            "(() => {{
                 class Temp extends {base} {{}}
                 let ok = true;
                 for (let i = 0; i < 4; i++) {{
                     const x = new Temp();
                     {mutate}
                     ok = ok && {check} && x instanceof Temp &&
                         Object.getPrototypeOf(x) === Temp.prototype;
                 }}
                 return ok;
             }})()"
        );
        assert_eq!(
            engine.eval_script(&script).expect("gc reuse"),
            "true",
            "round {round} {base}"
        );
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut crate::DefaultHost);
        if round % 4 == 3 {
            vm.collect_garbage(&mut crate::DefaultHost);
        }
    }

    let collisions = engine
        .eval_script(
            "(() => {
                 const bases = [Array, Map, Set, Error];
                 const classes = [];
                 const kinds = [];
                 for (let b = 0; b < 4; b++) {
                     for (let i = 0; i < 20; i++) {
                         classes.push(class extends bases[b] {});
                         kinds.push(b);
                     }
                 }
                 let ok = true;
                 for (let round = 0; round < 12; round++) {
                     for (let i = 0; i < classes.length; i++) {
                         const C = classes[i];
                         const x = new C();
                         const kind = kinds[i];
                         const protoOk = Object.getPrototypeOf(x) === C.prototype;
                         const instOk = x instanceof C;
                         let baseOk = false;
                         if (kind === 0) baseOk = Array.isArray(x);
                         else if (kind === 1) {
                             Map.prototype.set.call(x, 'k', 1);
                             baseOk = Map.prototype.get.call(x, 'k') === 1;
                         } else if (kind === 2) {
                             Set.prototype.add.call(x, 1);
                             baseOk = Set.prototype.has.call(x, 1);
                         } else baseOk = Error.isError(x);
                         ok = ok && protoOk && instOk && baseOk;
                     }
                 }
                 return ok;
             })()",
        )
        .expect("collisions");
    assert_eq!(collisions, "true");

    engine
        .eval_script(
            "let C = Array;
             for (let i = 0; i < 70; i++) C = class extends C {};
             0",
        )
        .expect("array chain");
    engine.realm_mut().vm.reset_fuel(1);
    let error = engine.eval_script("new C()").expect_err("array fuel");
    assert_eq!(error.kind, ErrorKind::InternalError);
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(u64::MAX);

    engine
        .eval_script(
            "let P = Promise;
             for (let i = 0; i < 70; i++) P = class extends P {};
             0",
        )
        .expect("promise chain");
    engine.realm_mut().vm.reset_fuel(1);
    let error = engine
        .eval_script("new P((r) => r(1))")
        .expect_err("promise fuel");
    assert_eq!(error.kind, ErrorKind::InternalError);
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(u64::MAX);

    engine.realm_mut().vm.reset_fuel(100);
    assert_eq!(
        engine.eval_script("new List(3).length").expect("list fuel"),
        "3"
    );
    assert_eq!(
        engine.eval_script("new MyMap().size").expect("map fuel"),
        "0"
    );
    assert_eq!(
        engine.eval_script("new MySet().size").expect("set fuel"),
        "0"
    );
    assert_eq!(
        engine
            .eval_script("new MyErr('ok').message")
            .expect("error fuel"),
        "ok"
    );
    assert_eq!(
        engine
            .eval_script("new MyPromise((r) => r(1)) instanceof MyPromise")
            .expect("promise fuel ok"),
        "true"
    );
    assert_eq!(
        engine
            .eval_script(
                "(() => {
                     try { new List(-1); return 'ok'; }
                     catch (e) { return e.name; }
                 })()"
            )
            .expect("range fuel"),
        "RangeError"
    );
}
