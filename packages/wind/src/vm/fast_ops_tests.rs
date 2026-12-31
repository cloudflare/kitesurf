// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn array_elements_are_overwritten_in_every_representation() {
    let source = "function put(a, i, v) { a[i] = v; return a } \
        const ints = [1, 2, 3], floats = [1.5, 2.5], mixed = ['a', {}, null]; \
        put(ints, 1, 9); put(ints, 2, 0.5); put(ints, 0, 'x'); \
        put(floats, 0, 7); put(floats, 1, NaN); put(floats, 1, undefined); \
        put(mixed, 0, 'b'); put(mixed, 1, 2); put(mixed, 3, 'end'); \
        [ints.join(), floats.join(), mixed.join(), mixed.length].join('|')";
    assert_eq!(eval(source), "x,9,0.5|7,|b,2,,end|4");
}

#[test]
fn protected_array_elements_still_take_the_full_path() {
    for (setup, expected) in [
        ("const a = Object.freeze([1, 2]);", "1"),
        ("const a = Object.seal([1, 2]);", "5"),
        (
            "const a = [1, 2]; Object.defineProperty(a, 0, { writable: false });",
            "1",
        ),
        (
            "const a = [1, 2]; Object.defineProperty(a, 0, { get: () => 8, set() {} });",
            "8",
        ),
        ("const a = Object.preventExtensions([1, 2]);", "5"),
    ] {
        let source = format!("{setup} for (let i = 0; i < 3; i++) a[0] = 5; String(a[0])");
        assert_eq!(eval(&source), expected, "{setup}");
    }
    let hole = "let seen = 0; const proto = Object.create(Array.prototype, \
        { 0: { set() { seen++ }, configurable: true } }); \
        const a = Object.setPrototypeOf([, 1], proto); \
        for (let i = 0; i < 3; i++) a[0] = 5; [seen, Object.hasOwn(a, 0)].join()";
    assert_eq!(eval(hole), "3,false");
}

#[test]
fn writes_to_an_array_prototype_reach_cached_readers() {
    let source = "const base = [1], child = Object.create(base); \
        const read = () => child[0]; const seen = [read(), read()]; \
        base[0] = 2; seen.push(read()); base[0] = 3; seen.push(read()); seen.join()";
    assert_eq!(eval(source), "1,1,2,3");
}

#[test]
fn push_one_tracks_representations_prototypes_and_gc() {
    let reps = "(() => {
        const a = [], b = [], c = [], d = [];
        for (let i = 0; i < 20; i++) a.push(i);
        b.push(-0); b.push(1.5); b.push(2);
        c.push(1); c.push(2.5); c.push('x');
        d.push('k'); d.push(null); d.push({ v: 9 });
        return [a.length, a[0], a[19], Object.is(b[0], -0), b[1], b[2],
            c.join(), d[0], String(d[1]), d[2].v].join('|');
    })()";
    assert_eq!(eval(reps), "20|0|19|true|1.5|2|1,2.5,x|k|null|9");

    let proto = "(() => {
        const warm = [];
        for (let i = 0; i < 5; i++) warm.push(i);
        Array.prototype.push(99);
        const seen = [];
        Object.defineProperty(Array.prototype, 1, {
            set(v) { seen.push(v) },
            configurable: true,
        });
        const a = [];
        a.push('first');
        a.push('second');
        delete Array.prototype[1];
        Array.prototype.length = 0;
        return [a.length, a[0], Object.hasOwn(a, 1), seen.join()].join('|');
    })()";
    assert_eq!(eval(proto), "2|first|false|second");

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var objs = []; for (let i = 0; i < 4; i++) objs.push({ n: i }); \
             var nums = []; for (let i = 0; i < 20; i++) nums.push(i); \
             var flts = []; for (let i = 0; i < 20; i++) flts.push(i + 0.5); 0",
        )
        .expect("setup");
    engine.eval_script("objs.push({ n: 4 }); 0").expect("grow");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    engine
        .eval_script("objs.push({ n: 5 }); objs.push({ n: 6 }); 0")
        .expect("push young");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("objs.map((o) => o.n).join()")
            .expect("read"),
        "0,1,2,3,4,5,6"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn loose_equality_matches_the_full_comparison() {
    let source = "const o = {}, p = {}; const v = [0, -0, 1, NaN, 1.5, '', '1', null, \
            undefined, false, true, 1n, o, p, [1]]; \
        let out = ''; for (const a of v) { for (const b of v) \
            out += (a == b ? 1 : 0) + ((a != b) === !(a == b) ? '' : '!'); out += ' ' } out";
    let expected = "110001000100000 110001000100000 001000100011001 000000000000000 \
        000010000000000 110001000100000 001000100011001 000000011000000 000000011000000 \
        110001000100000 001000100011001 001000100011001 000000000000100 000000000000010 \
        001000100011001 ";
    assert_eq!(eval(source), expected);
}
#[test]
fn fill_or_append_tracks_holes_appends_prototypes_and_gc() {
    let dense = "(() => {
        const h = new Array(4);
        for (let i = 0; i < 4; i++) h[i] = i * 10;
        h[4] = 40;
        const empty = [];
        for (let i = 0; i < 10; i++) empty[i] = i;
        empty[10] = 10.5;
        empty[11] = 'end';
        const promo = [1, 2];
        promo[0] = 1.5;
        promo[1] = 's';
        const gap = [1];
        gap[3] = 9;
        const huge = new Array(2000000);
        huge[7] = 77;
        huge[2000000] = 88;
        return [
            h.join(),
            h.length,
            empty.length,
            empty[0],
            empty[10],
            empty[11],
            promo.join(),
            gap.length,
            1 in gap,
            gap[3],
            huge.length,
            huge[7],
            huge[2000000],
        ].join('|');
    })()";
    assert_eq!(
        eval(dense),
        "0,10,20,30,40|5|12|0|10.5|end|1.5,s|4|false|9|2000001|77|88"
    );

    let proto = "(() => {
        const warm = new Array(4);
        for (let i = 0; i < 4; i++) warm[i] = i;
        let seen = '';
        Object.defineProperty(Array.prototype, 1, {
            set(v) { seen = seen ? seen + ',' + v : v; },
            configurable: true,
        });
        Object.defineProperty(Array.prototype, 2, {
            value: 'ro',
            writable: false,
            configurable: true,
        });
        const a = new Array(4);
        a[0] = 'ok';
        a[1] = 'hit';
        a[2] = 'blocked';
        const b = ['b0'];
        b[1] = 'app';
        let strictErr = 'none';
        try {
            (function () {
                'use strict';
                const c = new Array(4);
                c[2] = 'fail';
            })();
        } catch (e) {
            strictErr = e.name;
        }
        const own = [10, 20, 30];
        own[1] = 'overwrite-own';
        const blockedRead = a[2];
        delete Array.prototype[1];
        delete Array.prototype[2];
        return [
            a[0],
            Object.hasOwn(a, 1),
            Object.hasOwn(a, 2),
            blockedRead,
            Object.hasOwn(b, 1),
            seen,
            strictErr,
            own[1],
        ].join('|');
    })()";
    assert_eq!(
        eval(proto),
        "ok|false|false|ro|false|hit,app|TypeError|overwrite-own"
    );

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var holes = new Array(4); holes[0] = { n: 0 }; \
             var grew = []; grew[0] = { n: 10 }; \
             var promoted = [1, 2]; promoted[0] = { n: 20 }; 0",
        )
        .expect("setup");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    engine
        .eval_script(
            "holes[2] = { n: 2 }; holes[3] = { n: 3 }; \
             grew[1] = { n: 11 }; grew[2] = { n: 12 }; 0",
        )
        .expect("fill and append young");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(
                "[holes[0].n, holes[2].n, holes[3].n, grew[0].n, grew[1].n, grew[2].n, \
                 promoted[0].n].join()"
            )
            .expect("read"),
        "0,2,3,10,11,12,20"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn loose_eq_prim_and_typeof_value_match_v8() {
    let source = r#"
        function eq(a, b) { return a == b; }
        function neq(a, b) { return a != b; }
        var s1 = "hel" + "lo", s2 = "hello", s3 = "world";
        var sym1 = Symbol("a"), sym2 = Symbol("a");
        var eqs = [
            eq(s1, s2), eq(s1, s3), neq(s1, s3),
            eq(true, true), eq(true, false), eq(true, 1), eq(false, 0), eq(false, -0),
            eq(true, "1"), eq(false, ""), eq(false, " "), eq(true, "true"),
            eq(0, ""), eq(1, "1"), eq(NaN, NaN), eq(NaN, "NaN"),
            eq(sym1, sym1), eq(sym1, sym2), eq(sym1, "a"), eq(sym1, 0), eq(sym1, false),
            eq(1n, 1), eq(1n, "1"), eq(1n, 1n), eq(1n, 2n)
        ].map(Number).join("");
        var symObjErr = "";
        try { eq(sym1, { valueOf() { throw new TypeError("vof"); } }); }
        catch (e) { symObjErr = e.name + ":" + e.message; }
        var tVals = [undefined, null, true, 1, 1n, "a", sym1, {}, () => {}];
        var isStr = tVals.map(e => "string" == typeof e).map(Number).join("");
        var isFn = tVals.map(e => typeof e == "function").map(Number).join("");
        var notNum = tVals.map(e => typeof e != "number").map(Number).join("");
        var strictObj = tVals.map(e => "object" === typeof e).map(Number).join("");
        var strictNotSym = tVals.map(e => typeof e !== "symbol").map(Number).join("");
        var alias = (() => {
            let x = "hi";
            x = typeof x == "string";
            let y = "boolean" == typeof x;
            return [x, y].join(",");
        })();
        var undefG = [
            typeof never_declared_abc == "undefined",
            typeof never_declared_abc != "undefined"
        ].join(",");
        var side = (() => { let n = 0; let r = ("number" == typeof ++n); return [r, n].join(","); })();
        [eqs, symObjErr, isStr, isFn, notNum, strictObj, strictNotSym, alias, undefG, side].join("|")
    "#;
    assert_eq!(
        eval(source),
        "1011011111101100100001110|TypeError:vof|000001000|000000001\
         |111011111|010000010|111111011|true,true|true,false|true,1"
    );
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var a = 'x'.repeat(10000), b = 'x'.repeat(10000); 0")
        .expect("setup");
    engine.realm_mut().vm.reset_fuel(10);
    let error = engine
        .eval_script("var eq = (a == b); eq")
        .expect_err("fuel");
    assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}

#[test]
fn plain_array_word0_clears_on_prototype_mutations_and_recovers() {
    let mut engine = crate::Engine::new().expect("engine");
    let array_proto = engine
        .realm()
        .vm
        .intrinsics
        .array_proto
        .expect("array proto");
    let warm = |engine: &mut crate::Engine| {
        engine
            .eval_script("(() => { const w = []; for (let i = 0; i < 4; i++) w.push(i); })()")
            .expect("warm");
        if !cfg!(feature = "gc_zeal") {
            assert!(
                engine
                    .realm()
                    .vm
                    .heap
                    .shapes
                    .is_plain_array_proto(array_proto)
            );
        }
    };
    let assert_cleared = |engine: &crate::Engine, label: &str| {
        assert!(
            !engine
                .realm()
                .vm
                .heap
                .shapes
                .is_plain_array_proto(array_proto),
            "{label} must clear plain_array_word0"
        );
    };

    for (label, mutate, cleanup) in [
        (
            "Array.prototype[0]",
            "Array.prototype[0] = 'a0'",
            "Array.prototype.length = 0",
        ),
        (
            "Array.prototype.push",
            "Array.prototype.push('p')",
            "Array.prototype.length = 0",
        ),
        (
            "Array.prototype.unshift",
            "Array.prototype.unshift('u')",
            "Array.prototype.length = 0",
        ),
        (
            "Array.prototype.splice",
            "Array.prototype.splice(0, 0, 's')",
            "Array.prototype.length = 0",
        ),
        (
            "Array.prototype.length",
            "Array.prototype.length = 2",
            "Array.prototype.length = 0",
        ),
        (
            "defineProperty Array.prototype length",
            "Object.defineProperty(Array.prototype, 'length', { value: 2 })",
            "Array.prototype.length = 0",
        ),
        (
            "Array.prototype.fill",
            "Array.prototype.length = 2; Array.prototype.fill('f')",
            "Array.prototype.length = 0",
        ),
        (
            "Array.prototype setter",
            "Object.defineProperty(Array.prototype, 0, { set() {}, configurable: true })",
            "delete Array.prototype[0]; Array.prototype.length = 0",
        ),
        (
            "Object.prototype setter",
            "Object.defineProperty(Object.prototype, 1, { set() {}, configurable: true })",
            "delete Object.prototype[1]",
        ),
        (
            "Symbol.species Array.prototype",
            "(() => { class Sp extends Array { static get [Symbol.species]() { \
             return function () { return Array.prototype; }; } } \
             const s = new Sp(); s[0] = 10; s.slice(0); })()",
            "Array.prototype.length = 0",
        ),
        (
            "Object.setPrototypeOf",
            "Object.setPrototypeOf(Array.prototype, { 0: 'c' })",
            "Object.setPrototypeOf(Array.prototype, Object.prototype)",
        ),
    ] {
        warm(&mut engine);
        engine.eval_script(mutate).expect(label);
        assert_cleared(&engine, label);
        engine
            .eval_script("(() => { const probe = []; probe.push(1); probe.push(2); })()")
            .expect(label);
        assert_cleared(&engine, label);
        engine.eval_script(cleanup).expect(label);
        warm(&mut engine);
    }

    warm(&mut engine);
    engine
        .eval_script("(() => { for (let i = 0; i < 16; i++) ({ a: i }); })()")
        .expect("gc setup");
    let stats = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    if stats.objects_freed > 0 {
        assert_cleared(&engine, "gc sweep");
    }
    warm(&mut engine);

    let mut obj_engine = crate::Engine::new().expect("engine");
    let obj_array_proto = obj_engine
        .realm()
        .vm
        .intrinsics
        .array_proto
        .expect("array proto");
    obj_engine
        .eval_script("(() => { const w = []; for (let i = 0; i < 4; i++) w.push(i); })()")
        .expect("warm obj");
    if !cfg!(feature = "gc_zeal") {
        assert!(
            obj_engine
                .realm()
                .vm
                .heap
                .shapes
                .is_plain_array_proto(obj_array_proto)
        );
    }
    obj_engine
        .eval_script("Object.prototype[0] = 'o0'")
        .expect("obj proto elem");
    assert!(
        !obj_engine
            .realm()
            .vm
            .heap
            .shapes
            .is_plain_array_proto(obj_array_proto)
    );
    obj_engine
        .eval_script("(() => { const p = []; p.push(1); p.push(2); })()")
        .expect("obj probe");
    assert!(
        !obj_engine
            .realm()
            .vm
            .heap
            .shapes
            .is_plain_array_proto(obj_array_proto)
    );
}

#[test]
fn push_and_append_match_v8_under_prototype_mutations() {
    let source = r#"
        (() => {
            const warm = () => { const w = []; for (let i = 0; i < 4; i++) w.push(i); };
            const results = [];

            warm();
            Array.prototype.length = 2;
            Array.prototype.fill("f");
            const d = [];
            d.push(1);
            const dOut = "D:" + d.length + "," + d[0] + "," + d[1];
            Array.prototype.length = 0;
            results.push(dOut);

            warm();
            let eLog = "";
            Object.prototype[0] = "o0";
            Object.defineProperty(Object.prototype, 1, {
                set(v) { eLog += v + "/"; },
                configurable: true,
            });
            const e1 = ["x"];
            const e1Len = e1.push("y");
            const e2 = ["x"];
            e2[1] = "z";
            const eOut = "E:" + e1Len + "," + Object.hasOwn(e1, 1) + ","
                + Object.hasOwn(e2, 1) + "," + e2.length + "," + eLog;
            delete Object.prototype[0];
            delete Object.prototype[1];
            results.push(eOut);

            warm();
            let fLog = "";
            Object.defineProperty(Array.prototype, 0, {
                set(v) { fLog += v + "/"; },
                configurable: true,
            });
            const f1 = [];
            const f1Len = f1.push("hit");
            const f2 = [];
            f2[0] = "app";
            const fOut = "F:" + f1Len + "," + Object.hasOwn(f1, 0) + ","
                + f2.length + "," + Object.hasOwn(f2, 0) + "," + fLog;
            delete Array.prototype[0];
            Array.prototype.length = 0;
            results.push(fOut);

            warm();
            Object.defineProperty(Array.prototype, 0, {
                value: "ro",
                writable: false,
                configurable: true,
            });
            let gErr = "none";
            try {
                const g1 = [];
                g1.push(1);
            } catch (e) {
                gErr = e.name;
            }
            delete Array.prototype[0];
            Array.prototype.length = 0;
            results.push("G:" + gErr);

            warm();
            class Sp extends Array {
                static get [Symbol.species]() {
                    return function () { return Array.prototype; };
                }
            }
            const sp = new Sp();
            sp[0] = 10;
            sp.slice(0);
            const hOut = "H:" + Array.prototype.length + "," + Array.prototype[0];
            Array.prototype.length = 0;
            results.push(hOut);

            warm();
            Object.setPrototypeOf(Array.prototype, { 0: "custom" });
            const iArr = [];
            const iRead = iArr[0];
            const iLen = iArr.push("own");
            Object.setPrototypeOf(Array.prototype, Object.prototype);
            results.push("I:" + iRead + "," + iLen + "," + iArr[0]);

            warm();
            const np = Object.setPrototypeOf([], null);
            const npLen = Array.prototype.push.call(np, 7);
            np[1] = 8;
            let subLog = "";
            class Sub extends Array {}
            Object.defineProperty(Sub.prototype, 0, {
                set(v) { subLog += v + "/"; },
                configurable: true,
            });
            const sub = new Sub();
            sub.push("s0");
            results.push("J:" + npLen + "," + np[0] + "," + np[1] + ","
                + sub.length + "," + Object.hasOwn(sub, 0) + "," + subLog);

            return results.join("|");
        })()
    "#;
    assert_eq!(
        eval(source),
        "D:1,1,f|E:2,false,false,1,y/z/|F:1,false,0,false,hit/app/\
         |G:TypeError|H:1,10|I:custom,1,own|J:1,7,8,1,false,s0/"
    );
}

#[test]
fn hole_writes_match_v8_under_prototype_and_receiver_guards() {
    let source = r#"(() => {
        const warm = () => {
            const w = new Array(4);
            for (let i = 0; i < 4; i++) w[i] = i;
            return w;
        };
        const out = [];
        warm();
        const a = new Array(6);
        a[0] = 7;
        a[1] = 3.5;
        a[2] = "hi";
        a[3] = { n: 9 };
        a[4] = undefined;
        a[5] = null;
        delete a[1];
        a[1] = 3.5;
        out.push("A:" + [
            a[0], a[1], a[2], a[3].n, String(a[4]), String(a[5]), a[1] === 3.5,
        ].join(","));
        let bLog = "";
        Object.defineProperty(Array.prototype, 0, {
            set(v) { bLog += v + "/"; },
            configurable: true,
        });
        const b1 = new Array(2);
        b1[0] = "s1";
        const b2 = new Array(2);
        (() => { "use strict"; b2[0] = "s2"; })();
        const bOwn1 = Object.hasOwn(b1, 0);
        const bOwn2 = Object.hasOwn(b2, 0);
        delete Array.prototype[0];
        Array.prototype.length = 0;
        const b3 = new Array(2);
        b3[0] = "ok";
        out.push("B:" + [bOwn1, bOwn2, Object.hasOwn(b3, 0), b3[0], bLog].join(","));
        let cLog = "";
        Object.defineProperty(Object.prototype, 1, {
            set(v) { cLog += v + "/"; },
            configurable: true,
        });
        const c1 = new Array(2);
        c1[0] = "x";
        c1[1] = "y";
        const cOut = [Object.hasOwn(c1, 0), Object.hasOwn(c1, 1), c1[0], cLog];
        delete Object.prototype[1];
        out.push("C:" + cOut.join(","));
        Object.defineProperty(Array.prototype, 0, {
            value: "aro",
            writable: false,
            configurable: true,
        });
        const d1 = new Array(2);
        d1[0] = "x";
        const d1Own = Object.hasOwn(d1, 0);
        const d1Val = d1[0];
        let d1Err = "none";
        try {
            (() => { "use strict"; const d = new Array(2); d[0] = "x"; })();
        } catch (e) {
            d1Err = e.name;
        }
        delete Array.prototype[0];
        Array.prototype.length = 0;
        Object.defineProperty(Object.prototype, 1, {
            value: "oro",
            writable: false,
            configurable: true,
        });
        const d2 = new Array(2);
        d2[1] = "x";
        const d2Own = Object.hasOwn(d2, 1);
        const d2Val = d2[1];
        let d2Err = "none";
        try {
            (() => { "use strict"; const d = new Array(2); d[1] = "x"; })();
        } catch (e) {
            d2Err = e.name;
        }
        delete Object.prototype[1];
        out.push("D:" + [d1Own, d1Val, d1Err, d2Own, d2Val, d2Err].join(","));
        Array.prototype.push("p0", "p1");
        const e1 = new Array(2);
        e1[0] = "own0";
        out.push("E:" + [
            Object.hasOwn(e1, 0), e1[0], Object.hasOwn(e1, 1), e1[1], Array.prototype[0],
        ].join(","));
        Array.prototype.length = 0;
        let spLog = "";
        Object.setPrototypeOf(Array.prototype, Object.defineProperty({}, 0, {
            set(v) { spLog += v + "/"; },
            configurable: true,
        }));
        const f1 = new Array(2);
        f1[0] = "set";
        const fOwn = Object.hasOwn(f1, 0);
        Object.setPrototypeOf(Array.prototype, Object.prototype);
        out.push("F:" + [fOwn, spLog].join(","));
        let gLog = "";
        class Sub extends Array {}
        Object.defineProperty(Sub.prototype, 0, {
            set(v) { gLog += v + "/"; },
            configurable: true,
        });
        const g1 = new Sub(2);
        g1[0] = "sub";
        const g2 = new Array(2);
        Object.setPrototypeOf(g2, null);
        g2[0] = "np";
        out.push("G:" + [
            Object.hasOwn(g1, 0), gLog, Object.hasOwn(g2, 0), g2[0],
        ].join(","));
        const h = [];
        for (const make of [Object.preventExtensions, Object.seal, Object.freeze]) {
            const ha = make(new Array(2));
            ha[0] = "sloppy";
            h.push(Object.hasOwn(ha, 0));
            let err = "none";
            try {
                (() => {
                    "use strict";
                    const hb = make(new Array(2));
                    hb[0] = "strict";
                })();
            } catch (e) {
                err = e.name;
            }
            h.push(err);
        }
        out.push("H:" + h.join(","));
        const k1 = Object.keys({ a: 1, b: 2, c: 3 });
        const k2 = Object.keys({ a: 1, b: 2, c: 3 });
        delete k1[1];
        k1[1] = "z";
        const s1 = "x,y,z".split(",");
        const s2 = "x,y,z".split(",");
        delete s1[0];
        s1[0] = "w";
        out.push("I:" + [k1.join(), k2.join(), s1.join(), s2.join()].join(";"));
        const base = new Array(2);
        const child = Object.create(base);
        const read = () => child[0];
        const jSeen = [String(read()), String(read())];
        base[0] = 77;
        jSeen.push(read());
        out.push("J:" + jSeen.join(","));
        return out.join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "A:7,3.5,hi,9,undefined,null,true|B:false,false,true,ok,s1/s2/\
         |C:true,false,x,y/|D:false,aro,TypeError,false,oro,TypeError\
         |E:true,own0,false,p1,p0|F:false,set/|G:false,sub/,true,np\
         |H:false,TypeError,false,TypeError,false,TypeError\
         |I:a,z,c;a,b,c;w,y,z;x,y,z|J:undefined,undefined,77"
    );
}

#[test]
fn hole_writes_match_v8_with_frozen_prototypes() {
    let f1 = eval(
        r#"(() => {
            const warm = () => {
                const w = new Array(4);
                for (let i = 0; i < 4; i++) w[i] = i;
                return w;
            };
            warm();
            Object.freeze(Array.prototype);
            const a = new Array(2);
            (() => { "use strict"; a[0] = 42; })();
            return "F1:" + [Object.hasOwn(a, 0), a[0], a.length].join(",");
        })()"#,
    );
    assert_eq!(f1, "F1:true,42,2");
    let f2 = eval(
        r#"(() => {
            const warm = () => {
                const w = new Array(4);
                for (let i = 0; i < 4; i++) w[i] = i;
                return w;
            };
            warm();
            Array.prototype.push("p0");
            Object.freeze(Array.prototype);
            const a = new Array(2);
            a[0] = 42;
            let strictErr = "none";
            try {
                (() => { "use strict"; const b = new Array(2); b[0] = 42; })();
            } catch (e) {
                strictErr = e.name;
            }
            return "F2:" + [Object.hasOwn(a, 0), a[0], strictErr].join(",");
        })()"#,
    );
    assert_eq!(f2, "F2:false,p0,TypeError");
    let f3 = eval(
        r#"(() => {
            const warm = () => {
                const w = new Array(4);
                for (let i = 0; i < 4; i++) w[i] = i;
                return w;
            };
            warm();
            Object.prototype[0] = "o0";
            Object.freeze(Object.prototype);
            const a = new Array(2);
            a[0] = 42;
            let strictErr = "none";
            try {
                (() => { "use strict"; const b = new Array(2); b[0] = 42; })();
            } catch (e) {
                strictErr = e.name;
            }
            return "F3:" + [Object.hasOwn(a, 0), a[0], strictErr].join(",");
        })()"#,
    );
    assert_eq!(f3, "F3:false,o0,TypeError");
}

#[test]
fn hole_writes_rewarm_after_gc_and_keep_young_values_alive() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "(() => { const w = new Array(4); for (let i = 0; i < 4; i++) w[i] = i; })(); \
             var aged = new Array(4); aged[0] = { n: 10 }; 0",
        )
        .expect("setup");
    if !cfg!(feature = "gc_zeal") {
        let vm = &engine.realm().vm;
        assert!(
            vm.heap
                .shapes
                .is_plain_array_proto(vm.intrinsics.array_proto.unwrap())
        );
    }
    let stats = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    if stats.objects_freed > 0 {
        let vm = &engine.realm().vm;
        assert!(
            !vm.heap
                .shapes
                .is_plain_array_proto(vm.intrinsics.array_proto.unwrap())
        );
    }
    engine
        .eval_script("aged[1] = { n: 20 }; aged[2] = { n: 30 }; aged[3] = { n: 40 }; 0")
        .expect("fill");
    if !cfg!(feature = "gc_zeal") {
        let vm = &engine.realm().vm;
        assert!(
            vm.heap
                .shapes
                .is_plain_array_proto(vm.intrinsics.array_proto.unwrap())
        );
    }
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("[aged[0].n, aged[1].n, aged[2].n, aged[3].n].join()")
            .expect("read"),
        "10,20,30,40"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn packed_f64_in_capacity_appends_match_v8_guards() {
    let source = r#"(() => {
        const out = [];
        const make6 = () => {
            const a = [1.5, 2.5];
            for (let i = 2; i < 6; i++) a[i] = i + 0.5;
            return a;
        };
        make6();
        const a = [0x80000001, 1.5];
        a[2] = -0; a[3] = NaN; a[4] = Infinity;
        for (let i = 5; i < 70; i++) a[i] = i * 2 + 0.5;
        out.push("A:" + [
            a.length, a[0], a[1], Object.is(a[2], -0), Number.isNaN(a[3]), a[4], a[16], a[69],
        ].join(","));
        const p1 = make6(); p1[6] = "str"; p1[7] = { k: 7 };
        const p2 = make6(); p2[8] = 9.5;
        out.push("B:" + [
            p1.length, p1[0], p1[6], p1[7].k, p2.length,
            Object.hasOwn(p2, 6), Object.hasOwn(p2, 7), p2[8],
        ].join(","));
        let apLog = "";
        const c1 = make6(), c2 = make6();
        Object.defineProperty(Array.prototype, 6, {
            set(v) { apLog += v + "/"; }, configurable: true,
        });
        c1[6] = 5.5;
        (() => { "use strict"; c2[6] = 6.5; })();
        const cOut = [c1.length, Object.hasOwn(c1, 6), c2.length, Object.hasOwn(c2, 6), apLog];
        delete Array.prototype[6]; Array.prototype.length = 0;
        out.push("C:" + cOut.join(","));
        make6();
        let opLog = "";
        const d1 = make6();
        Object.defineProperty(Object.prototype, 6, {
            set(v) { opLog += v + "/"; }, configurable: true,
        });
        d1[6] = 7.5;
        const d1Out = [d1.length, Object.hasOwn(d1, 6), opLog];
        delete Object.prototype[6];
        const d2 = make6(), d3 = make6();
        Object.defineProperty(Array.prototype, 6, {
            value: 99, writable: false, configurable: true,
        });
        d2[6] = 8.5;
        const d2Own = Object.hasOwn(d2, 6), d2Len = d2.length, d2Val = d2[6];
        let d3Err = "none";
        try { (() => { "use strict"; d3[6] = 8.5; })(); } catch (e) { d3Err = e.name; }
        delete Array.prototype[6]; Array.prototype.length = 0;
        out.push("D:" + [...d1Out, d2Len, d2Own, d2Val, d3Err].join(","));
        make6();
        let spLog = "";
        const e1 = make6();
        Object.setPrototypeOf(Array.prototype, Object.defineProperty({}, 6, {
            set(v) { spLog += v + "/"; }, configurable: true,
        }));
        e1[6] = 10.5;
        const e1Out = [e1.length, Object.hasOwn(e1, 6), spLog];
        Object.setPrototypeOf(Array.prototype, Object.prototype);
        class Sub extends Array {}
        let subLog = "";
        const e2 = new Sub(1.5, 2.5);
        for (let i = 2; i < 6; i++) e2[i] = i + 0.5;
        Object.defineProperty(Sub.prototype, 6, {
            set(v) { subLog += v + "/"; }, configurable: true,
        });
        e2[6] = 3.5;
        const e3 = make6(); Object.setPrototypeOf(e3, null); e3[6] = 3.5;
        out.push("E:" + [
            ...e1Out, e2.length, Object.hasOwn(e2, 6), subLog, e3.length, e3[6],
        ].join(","));
        make6();
        const f = [];
        for (const make of [Object.preventExtensions, Object.seal, Object.freeze]) {
            const fa = make(make6()); fa[6] = 3.5;
            f.push(fa.length, Object.hasOwn(fa, 6));
            let err = "none";
            try { (() => { "use strict"; const fb = make(make6()); fb[6] = 3.5; })(); }
            catch (e) { err = e.name; }
            f.push(err);
        }
        const roLen = make6(); Object.defineProperty(roLen, "length", { writable: false });
        roLen[6] = 3.5;
        let roLenErr = "none";
        try { (() => { "use strict"; roLen[6] = 3.5; })(); } catch (e) { roLenErr = e.name; }
        const base = make6(), child = Object.create(base), read = () => child[6];
        const j0 = String(read()), j1 = String(read());
        base[6] = 3.5;
        out.push("F:" + [...f, roLen.length, roLenErr, j0, j1, read()].join(","));
        return out.join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "A:70,2147483649,1.5,true,true,Infinity,32.5,138.5|B:8,1.5,str,7,9,false,false,9.5\
         |C:6,false,6,false,5.5/6.5/|D:6,false,7.5/,6,false,99,TypeError\
         |E:6,false,10.5/,6,false,3.5/,7,3.5\
         |F:6,false,TypeError,6,false,TypeError,6,false,TypeError,6,TypeError,\
         undefined,undefined,3.5"
    );
}

#[test]
fn packed_f64_append_rewarms_after_gc_and_promotes_young_values() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "(() => { const w = [1.5, 2.5]; for (let i = 2; i < 6; i++) w[i] = i + 0.5; })(); \
             var aged = [1.5, 2.5]; for (let i = 2; i < 6; i++) aged[i] = i + 0.5; 0",
        )
        .expect("setup");
    let array_proto = engine.realm().vm.intrinsics.array_proto.unwrap();
    let plain = |engine: &crate::Engine| {
        engine
            .realm()
            .vm
            .heap
            .shapes
            .is_plain_array_proto(array_proto)
    };
    if !cfg!(feature = "gc_zeal") {
        assert!(plain(&engine));
    }
    let stats = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    if stats.objects_freed > 0 {
        assert!(!plain(&engine));
    }
    engine
        .eval_script("aged[6] = 6.5; aged[7] = 7.5; aged[8] = 8.5; 0")
        .expect("append");
    if !cfg!(feature = "gc_zeal") {
        assert!(plain(&engine));
    }
    engine
        .eval_script("aged[9] = { n: 99 }; 0")
        .expect("promote");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("[aged.length, aged[6], aged[8], aged[9].n].join()")
            .expect("read"),
        "10,6.5,8.5,99"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}
