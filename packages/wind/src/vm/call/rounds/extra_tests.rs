// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::{String, ToString};

use crate::error::JsError;
use crate::eval_fresh;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm};
use crate::{ElementsKind, Engine};

fn check(source: &str, expected: &str) {
    let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
    assert_eq!(actual, expected, "{source}");
}

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn map_foreach_mutations_rehash_and_clear() {
    check(
        r#"
        const m = new Map([["a", 1], ["b", 2], ["c", 3]]);
        const out = [];
        m.forEach((v, k) => {
            out.push(k + ":" + v);
            if (k === "a") { m.delete("b"); m.set("d", 4); }
            if (k === "c" && v === 3) { m.delete("c"); m.set("c", 30); }
        });
        out.join(",")
        "#,
        "a:1,c:3,d:4,c:30",
    );
    check(
        r#"
        const m = new Map(Array.from({ length: 40 }, (_, i) => ["k" + i, i]));
        const out = [];
        m.forEach((v, k) => {
            out.push(k + ":" + v);
            if (v === 2) {
                for (let i = 3; i <= 34; i++) m.delete("k" + i);
                for (let i = 100; i < 110; i++) m.set("n" + i, i);
            }
            if (v === 36) {
                for (let i = 110; i < 140; i++) m.set("g" + i, i);
            }
        });
        out.length + ":" + out.slice(0, 6).join(",") + ":" + out.slice(-3).join(",")
        "#,
        "48:k0:0,k1:1,k2:2,k35:35,k36:36,k37:37:g137:137,g138:138,g139:139",
    );
    check(
        r#"
        const m = new Map([["a", 1], ["b", 2]]);
        const out = [];
        m.forEach((v, k) => {
            out.push(k + ":" + v);
            if (k === "a") { m.clear(); m.set("z", 9); }
        });
        out.join(",")
        "#,
        "a:1,z:9",
    );
}

#[test]
fn set_foreach_mutations_and_rehash() {
    check(
        r#"
        const s = new Set([1, 2, 3, 4]);
        const out = [];
        s.forEach(function (v, k, self) {
            out.push(v + "=" + k + ":" + (self === s));
            if (v === 1) { s.delete(2); s.add(5); }
            if (v === 3) {
                for (let i = 10; i <= 44; i++) s.add(i);
                for (let i = 10; i <= 41; i++) s.delete(i);
            }
        });
        out.join(",")
        "#,
        "1=1:true,3=3:true,4=4:true,5=5:true,42=42:true,43=43:true,44=44:true",
    );
}

#[test]
fn map_set_foreach_thisarg_extra_params_sub_proxy_empty_and_replaced() {
    check(
        r#"
        const m = new Map([["x", 7]]);
        let seen = "";
        m.forEach(function (v, k, self, extra) {
            seen = this.tag + ":" + k + ":" + v + ":" + (self === m) + ":" + extra;
        }, { tag: "C" });
        class SubMap extends Map {}
        let count = 0;
        new SubMap([[1, 1], [2, 2], [3, 3]]).forEach(() => count++);
        let proxy;
        try {
            Map.prototype.forEach.call(new Proxy(m, {}), () => {});
            proxy = "no";
        } catch (e) {
            proxy = e.name;
        }
        [seen, count, proxy].join("|")
        "#,
        "C:x:7:true:undefined|3|TypeError",
    );
    check(
        r#"
        const out = [];
        for (const list of [new Map(), new Set()]) {
            try { list.forEach(123); } catch (e) { out.push(e.name); }
        }
        let calls = 0;
        new Map().forEach(() => calls++);
        new Set().forEach(() => calls++);
        out.push(calls);
        const mapForEach = Map.prototype.forEach;
        Map.prototype.forEach = function () { return "M" };
        out.push(new Map([[1, 2]]).forEach(() => {}));
        Map.prototype.forEach = mapForEach;
        const setForEach = Set.prototype.forEach;
        Set.prototype.forEach = function () { return "S" };
        out.push(new Set([1]).forEach(() => {}));
        Set.prototype.forEach = setForEach;
        const arrayFrom = Array.from;
        Array.from = function () { return "F" };
        out.push(Array.from({ length: 2 }, (v) => v));
        Array.from = arrayFrom;
        out.join("|")
        "#,
        "TypeError|TypeError|0|M|S|F",
    );
    check(
        r#"
        const out1 = [];
        const captured1 = [];
        let label = "a";
        new Map([[1, 1], [2, 2], [3, 3]]).forEach((v) => {
            let local = v;
            captured1.push(() => local);
            out1.push(label + v);
            label = String.fromCharCode(label.charCodeAt(0) + 1);
        });
        const out2 = [];
        Array.from({ length: 3 }, function (v, k, extra) {
            out2.push([String(v), k, String(extra), arguments.length].join(":"));
            return 0;
        });
        const captured2 = [];
        const result = Array.from({ length: 3 }, (_, i) => {
            let local = i * 10;
            captured2.push(() => local);
            return local;
        });
        [out1.join(","), out2.join(","), result.join(",")].join("|")
        "#,
        "a1,b2,c3|undefined:0:undefined:2,undefined:1:undefined:2,undefined:2:undefined:2|0,10,20",
    );
}

#[test]
fn array_from_plain_args_and_midloop_mutations() {
    check(
        r#"
        const out1 = [];
        Array.from({ length: 4 }, function (v, k) {
            out1.push(this.tag + ":" + v + ":" + k + ":" + arguments.length);
        }, { tag: "T" });
        const zero = Array.from({ length: 0 }, () => { throw new Error("no"); }).length;
        const nullProto = Object.assign(Object.create(null), { length: 3 });
        const even = Array.from(nullProto, (_, i) => i * 2).join(",");
        const tagged = Array.from({ length: 3, tag: "x" }, (_, i) => i + 1).join(",");
        [out1.join(","), zero, even, tagged].join("|")
        "#,
        "T:undefined:0:2,T:undefined:1:2,T:undefined:2:2,T:undefined:3:2|0|0,2,4|1,2,3",
    );
    check(
        r#"
        const obj = { length: 4 };
        const a = Array.from(obj, function (v, k) {
            if (k === 1) obj[2] = 99;
            return v;
        });
        const obj2 = { length: 3 };
        const b = Array.from(obj2, function (v, k) {
            if (k === 0) Object.defineProperty(Object.prototype, "1", { value: 77, configurable: true });
            return v;
        });
        delete Object.prototype[1];
        const obj3 = { length: 3 };
        const c = Array.from(obj3, function (v, k) {
            if (k === 0) Object.setPrototypeOf(obj3, { 2: 55 });
            return v;
        });
        const show = (list) => list.map((v) => String(v)).join(",");
        [show(a), show(b), show(c)].join("|")
        "#,
        "undefined,undefined,99,undefined|undefined,77,undefined|undefined,undefined,55",
    );
}

#[test]
fn array_from_subclass_species_setter_proxy_getter_and_errors() {
    check(
        r#"
        class Sub extends Array {}
        const sub = Sub.from({ length: 2 }, (_, i) => i + 10);
        const first = [sub instanceof Sub, sub.join(",")].join(":");

        Object.defineProperty(Array, Symbol.species, {
            get() { throw new Error("species"); },
            configurable: true,
        });
        const second = Array.from({ length: 2 }, (_, i) => i).join(",");

        let setterCalls = 0;
        Object.defineProperty(Array.prototype, "0", {
            set() { setterCalls++; },
            configurable: true,
        });
        const made = Array.from({ length: 2 }, (_, i) => i + 5);
        const third = setterCalls + ":" + made.join(",");
        delete Array.prototype[0];

        const log = [];
        const proxy = new Proxy({ length: 2 }, {
            get(target, key) { log.push(String(key)); return target[key]; },
        });
        const fourth = Array.from(proxy, (v, i) => String(v) + i).join(",");

        const getter = {
            get length() { log.push("lenG"); return 2; },
        };
        const fifth = Array.from(getter, (v, i) => i).join(",");
        const sixth = log.join(",");
        delete Array[Symbol.species];

        [first, second, third, fourth, fifth, sixth].join("|")
        "#,
        "true:10,11|0,1|0:5,6|undefined0,undefined1|0,1|Symbol(Symbol.iterator),length,0,1,lenG",
    );
    check(
        r#"
        Object.prototype[Symbol.iterator] = function* () { yield 10; yield 21; };
        let iter;
        try {
            iter = Array.from({ length: 2 }).join(",");
        } finally {
            delete Object.prototype[Symbol.iterator];
        }
        let nonCallable;
        try {
            Array.from({ length: 2 }, 123);
            nonCallable = "no";
        } catch (e) {
            nonCallable = e.name;
        }
        let thrown;
        try {
            Array.from({ length: 3 }, () => { throw new RangeError("stop"); });
            thrown = "no";
        } catch (e) {
            thrown = e.name + ":" + e.message;
        }
        [iter, nonCallable, thrown].join("|")
        "#,
        "10,21|TypeError|RangeError:stop",
    );
}

#[test]
fn array_from_plain_iterables_and_mapped_set_shortcut() {
    check(
        r#"
        (() => {
            const bytes = new Uint8Array([3, 1, 4]);
            const set = new Set(["a", "b", "c"]);
            const map = new Map([["k1", 10], ["k2", 20]]);
            const list = [7, 8];
            function* gen() { yield "g1"; yield "g2"; }
            function* badGen() { yield "x"; throw new RangeError("gen-boom"); }
            class Sub extends Array {}
            const err = (f) => { try { f(); return "no"; } catch (e) { return e.name; } };
            const text = "a😀b";
            const parts = [
                Array.from(bytes).join(","),
                Array.from(set).join(","),
                Array.from(set.values()).join(","),
                Array.from(text).length + ":" + Array.from(text).join("|"),
                Array.from(list).join(","),
                Array.from(list.keys()).join(","),
                Array.from(map, ([k, v]) => k + "=" + v).join(","),
                Array.from(map.keys()).join(","),
                Array.from(map.values()).join(","),
                Array.from(gen()).join(","),
                Array.from(bytes, undefined).join(","),
                Array.from(set, function (v, i) { return this.p + v + i; }, { p: "!" }).join(","),
                (Sub.from(set) instanceof Sub) + ":" + Sub.from(set).join(","),
                (() => { try { Array.from(badGen()); return "no"; }
                    catch (e) { return e.name + ":" + e.message; } })(),
                (() => { try { Array.from(set, () => { throw new RangeError("map-boom"); }); return "no"; }
                    catch (e) { return e.name + ":" + e.message; } })(),
                err(() => Array.from(null)),
                err(() => Array.from()),
                err(() => Array.from(set, 123)),
            ];
            return parts.join(" / ");
        })()
        "#,
        "3,1,4 / a,b,c / a,b,c / 3:a|😀|b / 7,8 / 0,1 / k1=10,k2=20 / k1,k2 / 10,20 / g1,g2 / 3,1,4 / !a0,!b1,!c2 / true:a,b,c / RangeError:gen-boom / RangeError:map-boom / TypeError / TypeError / TypeError",
    );
}

#[test]
fn array_from_mutated_set_iterator_bypasses_shortcut() {
    check(
        r#"
        (() => {
            const set = new Set([1, 2, 3]);
            const saved = Set.prototype[Symbol.iterator];
            let result;
            try {
                Set.prototype[Symbol.iterator] = function* () { yield 99; };
                result = Array.from(set).join(",") + "|" +
                    Array.from(set, (x) => x + 1).join(",");
            } finally {
                Set.prototype[Symbol.iterator] = saved;
            }
            return result;
        })()
        "#,
        "99|100",
    );
}

#[test]
fn array_from_typed_dense_results_handle_sizes_promotions_and_slow_paths() {
    fn kind_of(engine: &mut Engine, source: &str) -> Option<ElementsKind> {
        let list = engine.eval_value(source).expect(source).as_object();
        let heap = &engine.realm().vm.heap;
        list.and_then(|id| heap.elements_of(id))
            .and_then(|elements| heap.elements.get(elements))
            .cloned()
    }

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        run(&mut engine, "Array.from({ length: 0 }, (_, i) => i).length"),
        "0"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(kind_of(&mut engine, "Array.from({ length: 0 }, (_, i) => i)").is_none());
    }
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(&mut engine, "Array.from({ length: 1 }, (_, i) => i + 7)"),
            Some(ElementsKind::InlineI32 {
                len: 1,
                data: [7, 0, 0]
            })
        ));
    }
    assert_eq!(
        run(&mut engine, "Array.from({ length: 1 }, () => 'x').join('')"),
        "x"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(&mut engine, "Array.from({ length: 1 }, () => 'x')"),
            Some(ElementsKind::InlineValue(_))
        ));
    }
    assert_eq!(
        run(
            &mut engine,
            "(() => { const r = Array.from({ length: 1 }, () => undefined); return (0 in r) + ':' + r[0]; })()"
        ),
        "true:undefined"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(
                &mut engine,
                "Array.from({ length: 1 }, () => undefined)"
            ),
            Some(ElementsKind::InlineValue(v)) if v == Value::UNDEFINED
        ));
    }
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(&mut engine, "Array.from({ length: 3 }, (_, i) => i)"),
            Some(ElementsKind::InlineI32 {
                len: 3,
                data: [0, 1, 2]
            })
        ));
    }
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(&mut engine, "Array.from({ length: 16 }, (_, k) => k)"),
            Some(ElementsKind::PackedI32(data))
                if data.len() == 16 && data[0] == 0 && data[15] == 15
        ));
    }
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(
                &mut engine,
                "Array.from({ length: 8 }, (_, i) => i + 0.5)"
            ),
            Some(ElementsKind::PackedF64(data))
                if data.len() == 8 && data[0] == 0.5 && data[7] == 7.5
        ));
    }
    assert_eq!(
        run(
            &mut engine,
            "(() => { const r = Array.from({ length: 5 }, (_, i) => (i === 2 ? -0 : i)); return Object.is(r[2], -0) + ':' + r.join(','); })()"
        ),
        "true:0,1,0,3,4"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(
                &mut engine,
                "Array.from({ length: 5 }, (_, i) => (i === 2 ? -0 : i))"
            ),
            Some(ElementsKind::PackedF64(_))
        ));
    }
    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 5 }, (_, i) => (i === 2 ? 'two' : i)).join(',')"
        ),
        "0,1,two,3,4"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(
                &mut engine,
                "Array.from({ length: 5 }, (_, i) => (i === 2 ? 'two' : i))"
            ),
            Some(ElementsKind::PackedValues(data)) if data.len() == 5
        ));
    }
    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 5 }, (_, i) => (i === 3 ? { k: i } : i + 0.5)).map((v) => typeof v === 'object' ? v.k : v).join(',')"
        ),
        "0.5,1.5,2.5,3,4.5"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(
                &mut engine,
                "Array.from({ length: 5 }, (_, i) => (i === 3 ? { k: i } : i + 0.5))"
            ),
            Some(ElementsKind::PackedValues(data)) if data.len() == 5
        ));
    }
    assert_eq!(
        run(
            &mut engine,
            "(() => { const r = Array.from({ length: 6 }, () => undefined); return r.length + ':' + [0,1,2,3,4,5].map((i) => i in r ? 1 : 0).join(''); })()"
        ),
        "6:111111"
    );
    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 6 }, (v, k, extra) => k + (extra === undefined ? 10 : 0)).join(',')"
        ),
        "10,11,12,13,14,15"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(
                &mut engine,
                "Array.from({ length: 6 }, (v, k, extra) => k + (extra === undefined ? 10 : 0))"
            ),
            Some(ElementsKind::PackedI32(data)) if data == [10, 11, 12, 13, 14, 15]
        ));
    }
    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 5 }, (v, k, extra) => (k === 3 ? String(extra) : k)).join(',')"
        ),
        "0,1,2,undefined,4"
    );
    assert_eq!(
        run(
            &mut engine,
            "(() => { const o = { length: 6 }; return Array.from(o, (v, k) => { if (k === 1) o[3] = 99; return v === undefined ? k : v; }).join(','); })()"
        ),
        "0,1,2,99,4,5"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(matches!(
            kind_of(
                &mut engine,
                "(() => { const o = { length: 6 }; return Array.from(o, (v, k) => { if (k === 1) o[3] = 99; return v === undefined ? k : v; }); })()"
            ),
            Some(ElementsKind::PackedI32(data)) if data == [0, 1, 2, 99, 4, 5]
        ));
    }
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn array_from_typed_results_survive_mid_loop_gc_with_exact_accounting() {
    fn full(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        vm.collect_garbage(host);
        Ok(Value::UNDEFINED)
    }
    fn engine_with(functions: &[(&str, NativeFnPtr)]) -> Engine {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        for &(name, function) in functions {
            let atom = vm.intern(name);
            let value = vm.register_native(atom, function);
            vm.declare_global(atom, value, true);
        }
        engine
    }

    let mut engine = engine_with(&[("full", full)]);
    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 16 }, (_, i) => { if (i === 2 || i === 6 || i === 10) full(); return i < 5 ? i : { v: 'o' + i }; }).map((e) => typeof e === 'object' ? e.v : e).join(',')"
        ),
        "0,1,2,3,4,o5,o6,o7,o8,o9,o10,o11,o12,o13,o14,o15"
    );
    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 16 }, (_, i) => { if (i % 3 === 1) full(); return { v: 'p' + i }; }).map((o) => o.v).join(',')"
        ),
        "p0,p1,p2,p3,p4,p5,p6,p7,p8,p9,p10,p11,p12,p13,p14,p15"
    );
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
