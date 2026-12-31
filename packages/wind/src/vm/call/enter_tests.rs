// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::eval_fresh;

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, *expected, "{source}");
    }
}

#[test]
fn a_call_without_a_receiver_passes_undefined() {
    check(&[(
        "const strict = function () { 'use strict'; return String(this) };
         function sloppy() { return this === globalThis }
         function* gen() { 'use strict'; yield String(this) }
         const bound = strict.bind('b');
         const proxy = new Proxy(strict, { apply: (f, self) => 'proxy' + self });
         const names = [];
         for (const f of [class {}, 5, undefined]) try { f() } catch (e) { names.push(e.name) }
         const seen = [];
         for (let i = 0; i < 3; i++) seen.push([strict(), strict(strict(1, 2), 3), sloppy(), gen().next().value, bound(), proxy()].join());
         seen[2] + names.join('+')",
        "undefined,undefined,true,undefined,b,proxyundefinedTypeError+TypeError+TypeError",
    )]);
}

#[test]
fn a_primitive_receiver_is_wrapped_for_sloppy_functions_only() {
    check(&[(
        "Object.defineProperty(String.prototype, 'sloppy', { value() { return typeof this } });
         Object.defineProperty(String.prototype, 'strict', { value() { 'use strict'; return typeof this } });
         let r; for (let i = 0; i < 3; i++) r = ['a'.sloppy(), 'a'.strict()].join(); r",
        "object,string",
    )]);
}

/// What `new` reads from a function is remembered for all functions with the same
/// properties, which says nothing about the value of `prototype`.
#[test]
fn instances_follow_the_current_prototype() {
    check(&[(
        "function A() {} function B() {} const make = (F) => new F;
         for (let i = 0; i < 3; i++) { make(A); make(B) }
         const own = [make(A) instanceof A, make(B) instanceof B, make(A) instanceof B];
         const old = make(A); A.prototype = { tag: 1 }; B.prototype = 5;
         const plain = Object.getPrototypeOf(make(B)) === Object.prototype;
         class C { constructor() { this.c = 1 } } const arrow = () => 0; let error;
         for (const f of [arrow, arrow, Math.max, { m() {} }.m]) try { make(f); error = 'none' } catch (e) { error = e.name }
         [...own, make(A).tag, old.tag, plain, make(C).c, make(C) instanceof C, error].map(String).join()",
        "true,true,false,1,undefined,true,1,true,TypeError",
    )]);
}

/// Wrapping a receiver and creating an instance both allocate. The arguments must be
/// somewhere the collector looks at that time, although they are about to move.
#[test]
fn functions_with_many_locals_keep_their_arguments_alive() {
    let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
    let source = format!(
        "String.prototype.both = function (a, b) {{ return typeof this + this + a.v + b.v }};
         function P(a, b) {{ this.sum = a.v + b.v }}
         function wide() {{ let {}; const text = 'x'.both({{ v: 1 }}, {{ v: 2 }});
             return text + new P({{ v: 3 }}, {{ v: 4 }}).sum + new P(...[{{ v: v298 }}, {{ v: 1 }}]).sum + v299 }}
         let r; for (let i = 0; i < 3; i++) r = wide(); r",
        list.join(", ")
    );
    check(&[(&source, "objectx127299299")]);
}

#[test]
fn functions_with_many_locals_can_call_and_be_called() {
    let names: Vec<String> = (0..300).map(|n| format!("v{n}")).collect();
    let list = names.join(",");
    let source = format!(
        "function id(a, b) {{ let c; return [a, b, c].map(String).join('') }}
         function wide(x) {{ let {list}; {} = x; const r = id(x); return r + id(1, v299) + v299 + String(v7) }}
         let r; for (let i = 0; i < 3; i++) r = wide(i); r",
        names[299]
    );
    check(&[(&source, "2undefinedundefined12undefined2undefined")]);
}

#[test]
fn bound_fast_path_and_bailouts() {
    check(&[(
        "(() => {
            const box = { v: 10 };
            function sloppy(a, b) {
                const self = this === globalThis ? 'g' : this === box ? 'box'
                    : typeof this + ':' + this;
                return [self, a, b].map(String).join();
            }
            const strict = function (a, b) {
                'use strict';
                return [this === box ? 'box' : String(this), a, b].map(String).join();
            };
            const arrow = (function () { return (a) => this.v + a }).call(box);
            let cap = 7;
            const withCap = (function (a) { return this.v + cap + a }).bind(box);
            const fObj = sloppy.bind(box);
            const fNull = sloppy.bind(null);
            const fUndef = sloppy.bind(undefined);
            const fPrim = sloppy.bind('s');
            const fWrap = (function () { return this }).bind('x');
            const sObj = strict.bind(box);
            const sNull = strict.bind(null);
            const sPrim = strict.bind(5);
            const aBound = arrow.bind({ v: 99 });
            const withArg = sloppy.bind(box, 1);
            const chained = strict.bind('first').bind('second');
            const holder = { v: 99, m: fObj };
            const detachedCall = Function.prototype.call;
            function Ctor(x) { this.x = x }
            const BoundCtor = Ctor.bind({ x: 99 });
            class K {}
            const boundK = K.bind({});
            const boundGen = (function* (a) { yield this.v + a }).bind(box);
            const boundAsync = (async function (a) { return a }).bind(box);
            const boundMax = Math.max.bind(null);
            const boundProxy = new Proxy(strict, {}).bind('p');
            const rec = function (n) { return rec(n + 1) }.bind({});
            let out;
            for (let i = 0; i < 3; i++) {
                let kErr = 'none';
                try { boundK() } catch (e) { kErr = e.name }
                let dErr = 'none';
                try { detachedCall(strict, 'd', 7) } catch (e) { dErr = e.name }
                const inst = new BoundCtor(8);
                out = [
                    fObj(),
                    fObj(2, 3),
                    fNull(1),
                    fUndef(1),
                    fPrim(1),
                    String(fWrap() !== fWrap()),
                    sObj(4),
                    sNull(4),
                    sPrim(4),
                    String(aBound(5)),
                    String(withCap(3)),
                    withArg(2),
                    chained(4),
                    fObj.call({ v: 99 }, 5),
                    holder.m(6),
                    dErr,
                    String(inst instanceof Ctor) + ':' + inst.x,
                    kErr,
                    String(boundGen(2).next().value),
                    typeof boundAsync(1).then,
                    String(boundMax(3, 9, 4)),
                    boundProxy(1),
                ].join('|');
            }
            let rErr = 'none';
            try { rec(0) } catch (e) { rErr = e.name }
            return out + '|' + rErr;
        })()",
        "box,undefined,undefined|box,2,3|g,1,undefined|g,1,undefined|object:s,1,undefined\
        |true|box,4,undefined|null,4,undefined|5,4,undefined|15|20|box,1,2\
        |first,4,undefined|box,5,undefined|box,6,undefined|TypeError|true:8\
        |TypeError|12|function|9|p,1,undefined|RangeError",
    )]);
}

#[test]
fn bound_fast_path_wide_caller_lazy_and_eviction() {
    let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
    let wide = format!(
        "(() => {{
            const f = (function (a) {{ return this.base + a }}).bind({{ base: 10 }});
            function wide() {{
                let {};
                let r = 0;
                for (let i = 0; i < 3; i++) r = f(v299);
                return [r, v298, v299].join();
            }}
            return wide();
        }})()",
        list.join(", ")
    );
    check(&[(&wide, "309,298,299")]);

    let mut lazy = crate::Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        lazy.eval_script(
            "function add(a) { return this.base + a }
             const f = add.bind({ base: 4 });
             f(1) + f(2)",
        )
        .expect("lazy bound"),
        "11"
    );

    let mut engine = crate::Engine::new().expect("engine");
    let before_runs = crate::counters::total(crate::counters::Event::NestedRun);
    let before_slow = crate::counters::total(crate::counters::Event::SlowCall);
    let sum = engine
        .eval_script(
            "function inc(a) { return this.base + a }
             var f = inc.bind({ base: 1 });
             let s = 0;
             for (let i = 0; i < 40; i++) s += f(i);
             s",
        )
        .expect("bound loop");
    assert_eq!(sum, "820");
    assert_eq!(
        crate::counters::total(crate::counters::Event::NestedRun) - before_runs,
        1
    );
    assert_eq!(
        crate::counters::total(crate::counters::Event::SlowCall) - before_slow,
        0
    );
    engine.realm_mut().vm.chunks.note_eviction();
    assert_eq!(engine.eval_script("f(5)").expect("after eviction"), "6");
}

#[test]
fn bound_fast_path_with_bound_args() {
    check(&[(
        "(() => {
            const box = { v: 100 };
            function sloppy(a, b, c) {
                const self = this === globalThis ? 'g' : this === box ? 'box'
                    : typeof this + ':' + this;
                return [self, a, b, c, arguments.length].map(String).join();
            }
            const strict = function (a, b, c) {
                'use strict';
                return [this === box ? 'box' : String(this), a, b, c, arguments.length]
                    .map(String).join();
            };
            const b1Obj = sloppy.bind(box, 1);
            const b1Null = sloppy.bind(null, 1);
            const b1Prim = sloppy.bind('p', 1);
            const s1Null = strict.bind(null, 1);
            const s1Prim = strict.bind(5, 1);
            const b2Obj = sloppy.bind(box, 1, 2);
            const s2Undef = strict.bind(undefined, 1, 2);
            const b3Obj = sloppy.bind(box, 1, 2, 3);
            let out;
            for (let i = 0; i < 4; i++) {
                out = [
                    b1Obj(), b1Obj(2), b1Obj(2, 3), b1Obj(2, 3, 4),
                    b1Null(2), b1Prim(2), s1Null(2), s1Prim(2),
                    b2Obj(), b2Obj(3), b2Obj(3, 4), s2Undef(3), b3Obj(4),
                ].join('|');
            }
            function sum(a, b, c) { return this.v + a + b + c }
            const s1 = sum.bind(box, 10);
            const s2 = sum.bind(box, 10, 20);
            function* gen() { for (let k = 1; k <= 4; k++) yield k; }
            let parked = 0;
            for (const x of gen()) parked += s1(x, 1) + s2(x);
            return out + '|' + parked;
        })()",
        "box,1,undefined,undefined,1|box,1,2,undefined,2|box,1,2,3,3\
        |box,1,2,3,4|g,1,2,undefined,2|object:p,1,2,undefined,2\
        |null,1,2,undefined,2|5,1,2,undefined,2|box,1,2,undefined,2\
        |box,1,2,3,3|box,1,2,3,4|undefined,1,2,3,3|box,1,2,3,4|984",
    )]);

    let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
    let wide = format!(
        "(() => {{ const b1 = (function (a, b) {{ return a + b }}).bind(null, 15); \
         const b2 = (function (a, b, c) {{ return a + b + c }}).bind(null, 1, 20); \
         function wide() {{ let {}; let r = ''; \
         for (let i = 0; i < 3; i++) r = [b1(v299), b2(v299)].join(); \
         return [r, v298, v299].join(); }} return wide(); }})()",
        list.join(", ")
    );
    check(&[(&wide, "314,320,298,299")]);

    let mut engine = crate::Engine::new().expect("engine");
    let before_runs = crate::counters::total(crate::counters::Event::NestedRun);
    let before_slow = crate::counters::total(crate::counters::Event::SlowCall);
    let sum = engine
        .eval_script(
            "function add(a, b, c) { return this.base + a + b + c } \
             var f1 = add.bind({ base: 1 }, 2); \
             var f2 = add.bind({ base: 1 }, 2, 3); \
             let s = 0; for (let i = 0; i < 40; i++) s += f1(i, 1) + f2(i); s",
        )
        .expect("bound args loop");
    assert_eq!(sum, "1960");
    let runs = crate::counters::total(crate::counters::Event::NestedRun) - before_runs;
    let slow = crate::counters::total(crate::counters::Event::SlowCall) - before_slow;
    assert_eq!(runs, 1);
    assert_eq!(slow, 0);
    engine.realm_mut().vm.chunks.note_eviction();
    assert_eq!(
        engine
            .eval_script("f1(5, 1) + f2(5)")
            .expect("after eviction"),
        "20"
    );
}

#[test]
fn apply_fast_path_and_bailouts() {
    check(&[(
        "(() => {
            const box = { v: 10 };
            function sloppy(a, b) {
                const self = this === globalThis ? 'g' : this === box ? 'box'
                    : typeof this + ':' + this;
                return [self, a, b, arguments.length].map(String).join();
            }
            const strict = function (a, b) {
                'use strict';
                return [this === box ? 'box' : String(this), a, b, arguments.length]
                    .map(String).join();
            };
            function sumAll() {
                let total = this.v;
                for (let j = 0; j < arguments.length; j++) total += arguments[j];
                return total + ':' + arguments.length;
            }
            function joinAll() {
                return Array.prototype.join.call(arguments, '-') + ':' + arguments.length;
            }
            const arrow = (function () { return (a) => this.v + a }).call(box);
            let cap = 7;
            const withCap = function (a) { return this.v + cap + a };
            const empty = [];
            const i1 = [7];
            const i2 = [2, 3];
            const f1 = [1.5];
            const f2 = [1.5, 2.5];
            const v1 = ['a'];
            const v2 = ['a', 'b'];
            const i3 = [1, 2, 3];
            const f3 = [1.5, 2.5, 3.5];
            const v3 = ['x', 'y', 'z'];
            const i8 = [1, 2, 3, 4, 5, 6, 7, 8];
            const i9 = [1, 2, 3, 4, 5, 6, 7, 8, 9];
            const hole1 = Array(1);
            const hole2 = [1, ,];
            const hole3 = [1, , 3];
            const getterArr = [1];
            Object.defineProperty(getterArr, '0', { get() { return 42 } });
            const arrayLike = { length: 2, 0: 4, 1: 5 };
            const typed = new Int32Array([8, 9]);
            const proxyArr = new Proxy([6, 7], {});
            function argsForward() { return strict.apply(box, arguments) }
            const bound = strict.bind('b');
            class K {}
            function* gen(a) { yield this.v + a }
            async function asyncFn(a) { return a }
            const proxyFn = new Proxy(strict, {});
            const recArg = [1];
            const rec = function (n) { return rec.apply(null, recArg) };
            let out;
            Array.prototype[0] = 10;
            Array.prototype[1] = 20;
            try {
                for (let i = 0; i < 3; i++) {
                    let numErr = 'none';
                    try { strict.apply(box, 5) } catch (e) { numErr = e.name }
                    let kErr = 'none';
                    try { K.apply(box, i1) } catch (e) { kErr = e.name }
                    out = [
                        sloppy.apply(),
                        sloppy.apply(box),
                        sloppy.apply(null, null),
                        sloppy.apply(undefined, undefined),
                        strict.apply(null, null),
                        strict.apply(5, undefined),
                        strict.apply(box, empty),
                        sloppy.apply(box, i1),
                        sloppy.apply(box, i2),
                        strict.apply(box, f1),
                        strict.apply(box, f2),
                        strict.apply(box, v1),
                        strict.apply(box, v2),
                        sumAll.apply(box, i3),
                        sumAll.apply(box, f3),
                        joinAll.apply(box, v3),
                        sumAll.apply(box, i8),
                        sumAll.apply(box, i9),
                        strict.apply(box, i2, 99),
                        sloppy.apply('s', i1),
                        String(arrow.apply({ v: 99 }, i1)),
                        String(withCap.apply(box, i1)),
                        strict.apply(box, hole1),
                        strict.apply(box, hole2),
                        strict.apply(box, hole3),
                        strict.apply(box, getterArr),
                        strict.apply(box, arrayLike),
                        strict.apply(box, typed),
                        strict.apply(box, proxyArr),
                        argsForward(3, 4),
                        numErr,
                        bound.apply(box, i1),
                        kErr,
                        String(gen.apply(box, i1).next().value),
                        typeof asyncFn.apply(box, i1).then,
                        String(Math.max.apply(null, i3)),
                        proxyFn.apply(box, i1),
                        Function.prototype.apply.call(strict, box, i1),
                        Function.prototype.apply.call(strict),
                        sloppy.call(),
                        sloppy.call(box, 1),
                        sloppy.call('s', 1),
                        strict.call(box, 1, 2),
                    ].join('|');
                }
            } finally {
                delete Array.prototype[0];
                delete Array.prototype[1];
            }
            let rErr = 'none';
            try { rec(0) } catch (e) { rErr = e.name }
            return out + '|' + rErr;
        })()",
        "g,undefined,undefined,0|box,undefined,undefined,0|g,undefined,undefined,0\
        |g,undefined,undefined,0|null,undefined,undefined,0|5,undefined,undefined,0\
        |box,undefined,undefined,0|box,7,undefined,1|box,2,3,2|box,1.5,undefined,1\
        |box,1.5,2.5,2|box,a,undefined,1|box,a,b,2|16:3|17.5:3|x-y-z:3|46:8|55:9\
        |box,2,3,2|object:s,7,undefined,1|17|24|box,10,undefined,1|box,1,20,2\
        |box,1,20,3|box,42,undefined,1|box,4,5,2|box,8,9,2|box,6,7,2|box,3,4,2\
        |TypeError|b,7,undefined,1|TypeError|17|function|3|box,7,undefined,1\
        |box,7,undefined,1|undefined,undefined,undefined,0|g,undefined,undefined,0\
        |box,1,undefined,1|object:s,1,undefined,1|box,1,2,2|RangeError",
    )]);
}

#[test]
fn apply_fast_path_wide_caller_parked_gen_lazy_and_eviction() {
    let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
    let wide = format!(
        "(() => {{
            const box = {{ base: 10 }};
            function sum(a, b, c, d) {{ return this.base + a + b + c + d }}
            function wide() {{
                let {};
                const args = [1, 2, 3, v299];
                let r = 0;
                for (let i = 0; i < 3; i++) r = sum.apply(box, args);
                return [r, v298, v299].join();
            }}
            function* gen() {{
                let k = 1;
                while (k <= 4) {{ yield k; k += 1; }}
            }}
            let parked = 0;
            const more = [1, 2, 3, 4];
            for (const x of gen()) {{
                const list = [x, more[0], more[1], more[2]];
                parked += sum.apply(box, list);
            }}
            return wide() + '|' + parked;
        }})()",
        list.join(", ")
    );
    check(&[(&wide, "315,298,299|74")]);

    let mut lazy = crate::Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        lazy.eval_script(
            "const box = { base: 4 };
             function add(a, b) { return this.base + a + (b || 0) }
             const p1 = [1, 2], p2 = [3, 4];
             add.apply(box, p1) + add.apply(box, p2) + add.call(box, 5)",
        )
        .expect("lazy apply"),
        "27"
    );

    let mut engine = crate::Engine::new().expect("engine");
    let before_runs = crate::counters::total(crate::counters::Event::NestedRun);
    let before_slow = crate::counters::total(crate::counters::Event::SlowCall);
    let sum = engine
        .eval_script(
            "var box = { base: 1 };
             function inc(a, b) { return this.base + a + (b || 0) }
             var pair = [2, 3];
             let s = 0;
             for (let i = 0; i < 40; i++) s += inc.apply(box, pair) + inc.call(box, i);
             s",
        )
        .expect("apply loop");
    assert_eq!(sum, "1060");
    assert_eq!(
        crate::counters::total(crate::counters::Event::NestedRun) - before_runs,
        1
    );
    assert_eq!(
        crate::counters::total(crate::counters::Event::SlowCall) - before_slow,
        0
    );
    engine.realm_mut().vm.chunks.note_eviction();
    assert_eq!(
        engine
            .eval_script("inc.apply(box, pair) + inc.call(box, 5)")
            .expect("after eviction"),
        "12"
    );
}

#[test]
fn bound_calls_with_args_and_three_arg_apply_fast_paths() {
    check(&[
        (
            "function sloppy(a, b, c, d) { return [this === globalThis, a, b, c, d].join(','); }
             function strict(a, b, c, d) { 'use strict'; return [String(this), a, b, c, d].join(','); }
             const obj = { tag: 'o' };
             function tagFn(a, b, c) { 'use strict'; return [this && this.tag, a, b, c].join(','); }
             const h = [1, , 3];
             class Box { constructor(a, b, c) { this.s = a + b + c; } }
             [
               sloppy.bind(null)(1, 2, 3, 4),
               strict.bind(null)(1, 2, 3, 4),
               strict.bind(42, 1)(2, 3, 4),
               strict.bind(null, 1, 2)(),
               strict.bind(null, 1, 2)(3),
               strict.bind(null, 1, 2)(3, 4),
               strict.bind(null, 1, 2)(3, 4, 5),
               strict.bind(null, 1, 2, 3)(4),
               tagFn.bind(obj, 'x', 'y')('z'),
               strict.apply(null, [1, 2, 3]),
               tagFn.apply(obj, [1.5, 2.5, 3.5]),
               strict.apply(null, ['a', 'b', 'c']),
               strict.apply(null, h),
               Reflect.construct(Box, [10, 20, 30]).s,
             ].join('|')",
            "true,1,2,3,4|null,1,2,3,4|42,1,2,3,4|null,1,2,,|null,1,2,3,|null,1,2,3,4|null,1,2,3,4|null,1,2,3,4|o,x,y,z|null,1,2,3,|o,1.5,2.5,3.5|null,a,b,c,|null,1,,3,|60",
        ),
        (
            "function f(a, b, c) { 'use strict'; return [a, b, c].join(','); }
             const h = [1, , 3];
             Array.prototype[1] = 99;
             let out;
             try { out = f.apply(null, h); } finally { delete Array.prototype[1]; }
             out",
            "1,99,3",
        ),
    ]);
}

#[test]
fn fn_call_proto_shortcut_and_v8_edge_cases() {
    check(&[
        (
            "(() => {
                function strictShow(a, b, c) {
                    'use strict';
                    return [typeof this, String(this), a, b, arguments.length].join('|');
                }
                function sum9(a, b, c, d, e, f, g, h) {
                    'use strict';
                    return this.v + a + b + c + d + e + f + g + h;
                }
                function add3(a, b, c) {
                    'use strict';
                    return this.v + a + (b || 0) + (c || 0);
                }
                function sloppyShow(a) {
                    const t = this === globalThis ? 'global' : typeof this + ':' + this;
                    return t + '|' + a;
                }
                function strictThis(a) {
                    'use strict';
                    return typeof this + '|' + String(this) + '|' + a;
                }
                const box = { v: 100 };
                const arr = [10, 20, 30];
                let out;
                for (let i = 0; i < 4; i++) {
                    out = [
                        strictShow.call(),
                        strictShow.call(5),
                        strictShow.call(5, 1),
                        strictShow.call(5, 1, 2),
                        strictShow.call(5, 1, 2, 3),
                        strictShow.call(5, 1, 2, 3, 4),
                        sum9.call(box, 1, 2, 3, 4, 5, 6, 7, 8),
                        add3.call(box, arr[0]),
                        add3.call(box, arr[0], arr[1], arr[2]),
                        sloppyShow.call(),
                        sloppyShow.call(null, 1),
                        sloppyShow.call(undefined, 1),
                        sloppyShow.call(5, 1),
                        sloppyShow.call('s', 1),
                        sloppyShow.call(true, 1),
                        strictThis.call(null, 1),
                        strictThis.call(undefined, 1),
                        strictThis.call(5, 1),
                    ].join(';');
                }
                return out;
            })()",
            "undefined|undefined|||0;number|5|||0;number|5|1||1;number|5|1|2|2;number|5|1|2|3;number|5|1|2|4;136;110;160;global|undefined;global|1;global|1;object:5|1;object:s|1;object:true|1;object|null|1;undefined|undefined|1;number|5|1",
        ),
        (
            "(() => {
                const errStr = (f) => { try { return String(f()); } catch (e) { return String(e); } };
                const errName = (f) => { try { return String(f()); } catch (e) { return e.name; } };
                function strictThis(a) { 'use strict'; return typeof this + '|' + String(this) + '|' + a; }
                function sloppyShow(a) {
                    const t = this === globalThis ? 'global' : typeof this + ':' + this;
                    return t + '|' + a;
                }
                function pair(a, b) { 'use strict'; return this.x + ':' + a + ':' + b; }
                const call1 = (fn, self, x) => fn.call(self, x);
                const callN = (fn, self, x) => fn.call(self, x);
                for (let i = 0; i < 5; i++) {
                    call1(strictThis, null, i);
                    callN(Object.prototype.hasOwnProperty, { k: 1 }, 'k');
                }
                const own = function(a) { return a; };
                own.call = function(t, a) { return 'shadow' + a; };
                class A {}
                const ownRes = call1(own, null, 1);
                const classRes = errStr(() => call1(A, {}, 1));
                const sloppyWarm = call1(sloppyShow, 5, 1);
                const nativeOnClosure = String(call1(Object.prototype.hasOwnProperty, { k: 1 }, 'k'));
                const closureOnNative = callN(strictThis, 5, 1);
                const orig = Function.prototype.call;
                Function.prototype.call = function(t, a) { return 'patched' + a; };
                let patched;
                try { patched = call1(strictThis, null, 2); } finally { Function.prototype.call = orig; }
                const restored = call1(strictThis, 5, 2);
                const log1 = [];
                const g = function() {};
                Object.defineProperty(g, 'call', {
                    get() {
                        log1.push('get');
                        return function(t, x) { log1.push('call'); return 'g' + x; };
                    },
                });
                const gr = g.call(null, (log1.push('arg'), 7));
                const log2 = [];
                function getCallee() {
                    log2.push('callee');
                    const h = function(x) { log2.push('body'); return x; };
                    Object.defineProperty(h, 'call', {
                        get() { log2.push('getcall'); return Function.prototype.call; },
                    });
                    return h;
                }
                const er = getCallee().call(null, (log2.push('arg'), 3));
                const pTrap = new Proxy(function(a, b) { return a + b; }, {
                    apply(t, self, args) { return 'trap:' + self + ':' + args.join(','); },
                });
                const pNoTrap = new Proxy(function(a) { return this.x + ':' + a; }, {});
                const b0 = pair.bind({ x: 9 });
                const b1 = pair.bind({ x: 9 }, 10);
                let br0, br1, br2;
                for (let i = 0; i < 4; i++) {
                    br0 = b0.call({ x: 0 }, 1);
                    br1 = b1.call({ x: 0 }, 2);
                    br2 = b0.call();
                }
                const c = Function.prototype.call;
                String.prototype.call = Function.prototype.call;
                let primErr;
                try { primErr = errName(() => 'a'.call(null)); } finally { delete String.prototype.call; }
                return [
                    ownRes,
                    classRes,
                    sloppyWarm,
                    nativeOnClosure,
                    closureOnNative,
                    patched,
                    restored,
                    log1.join(',') + '=>' + gr,
                    log2.join(',') + '=>' + er,
                    pTrap.call(null, 1, 2),
                    pNoTrap.call({ x: 9 }, 1),
                    br0,
                    br1,
                    br2,
                    c.call(pair, { x: 4 }, 1),
                    errName(() => c()),
                    pair.call.call(pair, { x: 5 }, 6, 7),
                    Function.prototype.apply.call(pair, { x: 5 }, [6, 7]),
                    primErr,
                ].join(';');
            })()",
            "shadow1;TypeError: Class constructor A cannot be invoked without 'new';object:5|1;true;number|5|1;patched2;number|5|2;get,arg,call=>g7;callee,getcall,arg,body=>3;trap:null:1,2;9:1;9:1:undefined;9:10:2;9:undefined:undefined;4:1:undefined;TypeError;5:6:7;5:6:7;TypeError",
        ),
    ]);
}

#[test]
fn fn_call_computed_arg_targets_and_edge_cases() {
    check(&[
        (
            "(() => {
                const has = Object.prototype.hasOwnProperty;
                const user = { id: 1, name: 'Ann', email: 'a@b', age: 41 };
                const keys = ['id', 'name', 'email', 'age', 'missing'];
                const hits = [];
                for (let i = 0; i < 10; i++) {
                    hits.push(has.call(user, keys[i % 5]) ? 1 : 0);
                }
                let getCalls = 0;
                const acc = { a: 1, get g() { getCalls++; return 9; } };
                const akeys = ['a', 'g', 'z'];
                let accHas = '';
                for (let i = 0; i < 6; i++) {
                    accHas += has.call(acc, akeys[i % 3]) ? '1' : '0';
                }
                const readG = acc[akeys[1]];
                const px = new Proxy({ k: 1 }, {
                    getOwnPropertyDescriptor(t, p) {
                        return p === 'virt'
                            ? { configurable: true, value: 1 }
                            : Reflect.getOwnPropertyDescriptor(t, p);
                    },
                });
                const pkeys = ['k', 'virt', 'no'];
                let pxRes = '';
                for (let i = 0; i < 3; i++) pxRes += has.call(px, pkeys[i]) ? '1' : '0';
                let nullErr = '', zeroErr = '';
                try { has.call(null, keys[0]); } catch (e) { nullErr = e.name; }
                try { has.call(); } catch (e) { zeroErr = e.name; }
                let convCalls = 0;
                const keyObj = { toString() { convCalls++; return 'id'; } };
                const convRes = has.call(user, [keyObj][0]);
                const undefRes = has.call({ undefined: 1 });
                return [
                    hits.join(''), accHas, readG, getCalls, pxRes,
                    nullErr, zeroErr, convRes, convCalls, undefRes,
                ].join('|');
            })()",
            "1111011110|110110|9|1|110|TypeError|TypeError|true|1|true",
        ),
        (
            "(() => {
                const slice = Array.prototype.slice;
                const ks = [0, 1, 2, -1];
                function take(a, b, c, d, idx) {
                    return slice.call(arguments, ks[idx & 3]).join(',');
                }
                const out = [];
                for (let i = 0; i < 8; i++) out.push(take(10, 20, 30, 40, i));
                const ends = [3, 4];
                function take2(a, b, c, d, idx) {
                    return slice.call(arguments, ks[idx & 1], ends[idx & 1]).join(',');
                }
                const two = [take2(1, 2, 3, 4, 0), take2(1, 2, 3, 4, 1)].join('/');
                const al = { 0: 'x', 1: 'y', 2: 'z', length: 3 };
                const alRes = slice.call(al, ks[1]).join(',');
                const vObj = { valueOf() { return 2; } };
                const convRes = slice.call([5, 6, 7, 8], [vObj][0]).join(',');
                let zeroErr = '';
                try { slice.call(); } catch (e) { zeroErr = e.name; }
                return [out.slice(4).join(';'), two, alRes, convRes, zeroErr].join('|');
            })()",
            "10,20,30,40,4;20,30,40,5;30,40,6;7|1,2,3/2,3,4|y,z|7,8|TypeError",
        ),
        (
            "(() => {
                const toStr = Object.prototype.toString;
                const custom = { [Symbol.toStringTag]: 'Custom' };
                let tagGets = 0;
                const getterTag = { get [Symbol.toStringTag]() { tagGets++; return 'Dyn'; } };
                const values = [
                    1, 'a', true, null, undefined, {}, [1], () => {},
                    new Date(0), /a/, custom, getterTag,
                ];
                const out = [];
                for (let i = 0; i < values.length * 2; i++) {
                    out.push(toStr.call(values[i % values.length]));
                }
                const extra = toStr.call(values[0], [99][0]);
                const zero = toStr.call();
                return [out.slice(values.length).join(','), tagGets, extra, zero].join('|');
            })()",
            "[object Number],[object String],[object Boolean],[object Null],[object Undefined],[object Object],[object Array],[object Function],[object Date],[object RegExp],[object Custom],[object Dyn]|2|[object Number]|[object Undefined]",
        ),
        (
            "(() => {
                const push = Array.prototype.push;
                const f = (x) => x * 2 + 1;
                const list = [];
                let len = 0;
                for (let i = 0; i < 6; i++) len = push.call(list, f(i));
                const multi = push.call(list, f(10), f(11));
                const emptyArg = push.call(list);
                const al = { 0: 'a', length: 1 };
                const alLen = push.call(al, f(3));
                const frozen = Object.freeze([1]);
                let frozenErr = '';
                try { push.call(frozen, f(1)); } catch (e) { frozenErr = e.name; }
                return [list.join(','), len, multi, emptyArg, alLen, al[1], frozenErr].join('|');
            })()",
            "1,3,5,7,9,11,21,23|6|8|8|2|7|TypeError",
        ),
        (
            "(() => {
                function strictFn(x) { 'use strict'; return typeof this + ':' + (this && this.v) + ':' + x; }
                function sloppyFn(x) {
                    return (this === globalThis ? 'global' : typeof this + ':' + this) + ':' + x;
                }
                function sum3(a, b, c) { 'use strict'; return this.v + a + b + c; }
                const xs = [1, 2, 3, 4], ys = [10, 20, 30, 40];
                const box = { v: 100 };
                let last = '';
                for (let i = 0; i < 6; i++) {
                    last = strictFn.call(box, xs[i & 3] + ys[i & 3]);
                }
                const rNull = strictFn.call(null, xs[0] + ys[0]);
                const rSloppy = sloppyFn.call(null, xs[1] + ys[1]);
                const rPrim = sloppyFn.call(5, xs[2] + ys[2]);
                const r3 = sum3.call(box, xs[0] + 1, ys[0] + 2, xs[1] + ys[1]);
                const bound = strictFn.bind({ v: 7 });
                const rBound = bound.call(box, xs[0] + ys[0]);
                const px = new Proxy(strictFn, {
                    apply(t, s, args) { return 'px:' + s.v + ':' + args[0]; },
                });
                const rPx = px.call(box, xs[1] + ys[1]);
                class C {}
                let clsErr = '';
                try { C.call(box, xs[0] + ys[0]); } catch (e) { clsErr = e.name; }
                return [last, rNull, rSloppy, rPrim, r3, rBound, rPx, clsErr].join('|');
            })()",
            "object:100:22|object:null:11|global:22|object:5:33|136|object:7:11|px:100:22|TypeError",
        ),
        (
            "(() => {
                const max = Math.max;
                const a = [3, -5, 1.5, -0, NaN];
                const b = [7, -2, 1.25, 0, 4];
                const res = [];
                for (let i = 0; i < 10; i++) {
                    const v = max.call(null, a[i % 5], b[i % 5]);
                    res.push(Object.is(v, -0) ? '-0' : String(v));
                }
                const zero = String(max.call(null));
                const one = String(max.call(null, a[0]));
                const three = String(max.call(null, a[0], b[0], a[2] + 10));
                const vObj = { valueOf() { return 42; } };
                const conv = String(max.call(null, a[0], [vObj][0]));
                return [res.slice(5).join(','), zero, one, three, conv].join('|');
            })()",
            "7,-2,1.5,0,NaN|-Infinity|3|11.5|42",
        ),
    ]);
}

#[test]
fn inline_bound_closure_calls_meta_flattening_construct_and_gc() {
    let mut engine = crate::Engine::new().expect("engine");
    let res = engine
        .eval_script(
            r#"
            function strictFn(a, b) {
                'use strict';
                const self = this && typeof this === 'object' ? this.v : String(this);
                const av = a && typeof a === 'object' ? a.a : String(a);
                return self + ':' + av + ':' + String(b);
            }
            function sloppyFn(a, b) {
                const self = this === globalThis ? 'g'
                    : typeof this === 'object' && this !== null
                        ? (this.v !== undefined ? this.v : 'box:' + String(this))
                        : String(this);
                const av = a && typeof a === 'object' ? a.a : String(a);
                return self + ':' + av + ':' + String(b);
            }
            const box = { v: 10 };
            const argObj = { a: 7 };
            const sObj = strictFn.bind(box);
            const sNullObj = strictFn.bind(null, argObj);
            const sUndefStr = strictFn.bind(undefined, 's');
            const sPrim = strictFn.bind('prim');
            const lObj = sloppyFn.bind(box);
            const lNullObj = sloppyFn.bind(null, argObj);
            const lUndefStr = sloppyFn.bind(undefined, 's');
            const lPrim = sloppyFn.bind('prim');

            const asyncBound = (async function (x) { return this.v + x; }).bind({ v: 10 });
            var asyncOut = 0;
            asyncBound(5).then(v => { asyncOut = v; });

            const metaB = strictFn.bind(box, argObj);
            const lenBefore = metaB.length;
            const nameVal = metaB.name;
            metaB.extra = 42;
            metaB.foo = 99;
            const lenAfter = metaB.length;
            const metaCall = metaB(5);

            function add3(a, b, c) { 'use strict'; return this.v + a + b + c; }
            const flatRes = add3.bind(box, 1).bind({ v: 999 }, 2)(3);

            function Ctor(a, b) { this.sum = a + b; }
            const BoundCtor = Ctor.bind(null, 10);
            const inst = new BoundCtor(20);
            const isInst = inst instanceof Ctor.bind(null);

            class Cls { constructor(x) { this.x = x; } }
            const boundCls = Cls.bind(null, 1);
            let clsErr = 'none';
            try { boundCls(); } catch (e) { clsErr = e.name; }

            let callViaFnCall = '';
            for (let i = 0; i < 4; i++) {
                callViaFnCall = sObj.call({ v: 999 }, 7, 8) + '/' + metaB.call({ v: 999 }, 5);
            }

            let warm = '';
            for (let i = 0; i < 4; i++) {
                warm = [
                    sObj(1, 2),
                    sNullObj(2),
                    sUndefStr(3),
                    sPrim(4, 5),
                    lObj(1, 2),
                    lNullObj(2),
                    lUndefStr(3),
                    lPrim(4, 5),
                ].join(',');
            }
            [
                warm,
                lenBefore,
                lenAfter,
                nameVal,
                metaB.extra + ':' + metaB.foo,
                metaCall,
                flatRes,
                inst.sum + ':' + isInst,
                clsErr,
                callViaFnCall,
            ].join('|')
            "#,
        )
        .expect("inline bound eval");
    assert_eq!(
        res,
        "10:1:2,null:7:2,undefined:s:3,prim:4:5,10:1:2,g:7:2,g:s:3,box:prim:4:5\
         |1|1|bound strictFn|42:99|10:7:5|16|30:true|TypeError|10:7:8/10:7:5"
    );
    assert_eq!(engine.eval_script("asyncOut").expect("async result"), "15");

    engine
        .eval_script(
            "function target(a, b) { 'use strict'; return this.v + a.v + b; } \
             var kept0 = null, kept1 = null; \
             function makeInline() { \
               kept0 = target.bind({ v: 100 }); \
               kept1 = target.bind({ v: 200 }, { v: 30 }); \
             } \
             makeInline();",
        )
        .expect("setup inline gc");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut crate::DefaultHost);
    vm.collect_garbage(&mut crate::DefaultHost);
    let closures_before = vm.heap.closures.held_bytes();
    let upvals_before = vm.heap.upval_lists.held_bytes();

    engine.eval_script("makeInline();").expect("rebind inline");
    let vm = &mut engine.realm_mut().vm;
    assert!(vm.heap.closures.held_bytes() <= closures_before);
    assert!(vm.heap.upval_lists.held_bytes() <= upvals_before);

    // Young and full collections must preserve inline bound target, this, and arg0
    // stored in granule 2 even when no ClosureData or UpvalList was allocated.
    vm.collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("kept0({ v: 5 }, 6) + ':' + kept1(7)")
            .expect("after young gc"),
        "111:237"
    );
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut crate::DefaultHost);
    vm.collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("kept0({ v: 8 }, 9) + ':' + kept1(11)")
            .expect("after full gc"),
        "117:241"
    );
}

#[test]
fn cached_proto_apply_and_apply_arguments_fast_paths_and_invalidations() {
    use crate::compiler::bytecode::IcKind;
    use crate::counters::{Event, total};

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            const box = { v: 10 };
            function sumStrict(a, b, c, d) {
                'use strict';
                const base = this && typeof this === 'object' ? this.v : 0;
                return base + (a || 0) + (b || 0) + (c || 0) + (d || 0);
            }
            function sumSloppy(a, b, c, d) {
                const base = this === globalThis ? 100 : this.v;
                return base + (a || 0) + (b || 0) + (c || 0) + (d || 0);
            }
            const a1 = [1], a3 = [1, 2, 3], a4 = [1, 2, 3, 4];
            function runMono(f, recv, x1, x3, x4) {
                return [
                    f.apply(recv, x1),
                    f.apply(recv, x3),
                    f.apply(null, null),
                    f.apply(recv),
                    f.apply(),
                    f.apply(recv, x4),
                ].join(',');
            }
            for (let i = 0; i < 4; i++) runMono(sumStrict, box, a1, a3, a4);
            "#,
        )
        .expect("warm mono apply");

    let has_proto_method = {
        let vm = &engine.realm().vm;
        let atom = vm.atoms.find("runMono").expect("runMono atom");
        let id = vm
            .global_binding(atom)
            .expect("runMono global")
            .value
            .as_object()
            .expect("runMono closure");
        let chunk = crate::vm::call::closure_parts(vm, id)
            .expect("closure parts")
            .1;
        vm.chunks
            .get(chunk)
            .and_then(|entry| entry.as_resident())
            .is_some_and(|body| {
                body.ics
                    .iter()
                    .any(|cache| cache.kind() == IcKind::ProtoMethod)
            })
    };
    assert!(has_proto_method, "expected ProtoMethod IC on f.apply");

    let misses_before = total(Event::ReadMiss);
    let mono_out = engine
        .eval_script("runMono(sumStrict, box, a1, a3, a4)")
        .expect("hot mono apply");
    assert_eq!(mono_out, "11,16,0,10,0,20");
    assert_eq!(total(Event::ReadMiss) - misses_before, 0);

    let mixed_out = engine
        .eval_script(
            r#"
            function callMixed(fn, recv, args) { return fn.apply(recv, args); }
            const bound1 = sumStrict.bind({ v: 50 }, 2);
            const bad = Object.create(Function.prototype);
            for (let i = 0; i < 4; i++) callMixed(sumStrict, box, [1, 2]);
            let badErr = 'none';
            try { callMixed(bad, box, [1]); } catch (e) { badErr = e.name; }
            [
                callMixed(sumStrict, box, [3, 4]),
                callMixed(bound1, box, [5]),
                callMixed(Math.max, null, [2, 9, 4]),
                badErr,
            ].join('|')
            "#,
        )
        .expect("mixed apply");
    assert_eq!(mixed_out, "17|57|9|TypeError");

    // Invalidation: eviction + GC, shadowing f.apply, changing prototype, and replacing
    // Function.prototype.apply must all observe the updated callee without stale hits.
    engine.realm_mut().vm.chunks.note_eviction();
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("runMono(sumStrict, box, a1, a3, a4)")
            .expect("after eviction and gc"),
        "11,16,0,10,0,20"
    );

    let inv_out = engine
        .eval_script(
            r#"
            const args2 = [2, 3];
            function callOne(f, recv, args) { return f.apply(recv, args); }
            for (let i = 0; i < 4; i++) callOne(sumStrict, box, args2);
            const shadowed = function (a, b) { 'use strict'; return this.v + a + b; };
            shadowed.apply = () => 'shadowed';
            const rShadow = callOne(shadowed, box, args2);
            const customProto = Object.create(Function.prototype);
            customProto.apply = () => 'proto';
            const reproto = function (a, b) { 'use strict'; return this.v + a + b; };
            Object.setPrototypeOf(reproto, customProto);
            const rProto = callOne(reproto, box, args2);
            const origApply = Function.prototype.apply;
            Function.prototype.apply = function () { return 'replaced'; };
            const rReplaced = callOne(sumStrict, box, args2);
            Function.prototype.apply = origApply;
            const rRestored = callOne(sumStrict, box, args2);
            [rShadow, rProto, rReplaced, rRestored].join('|')
            "#,
        )
        .expect("apply invalidations");
    assert_eq!(inv_out, "shadowed|proto|replaced|15");

    let args_out = engine
        .eval_script(
            r#"
            function fwdStrict() { return sumStrict.apply(this, arguments); }
            function fwdSloppy() { return sumSloppy.apply(this, arguments); }
            function fwdCustom() { return targetApply.apply(this, arguments); }
            const targetApply = function (a, b) { 'use strict'; return this.v + (a || 0) + (b || 0); };
            let out = '';
            for (let i = 0; i < 4; i++) {
                out = [
                    fwdStrict.call(box),
                    fwdStrict.call(box, 1),
                    fwdStrict.call(box, 1, 2),
                    fwdStrict.call(box, 1, 2, 3),
                    fwdStrict.call(box, 1, 2, 3, 4, 5),
                    fwdSloppy.call(null),
                    fwdSloppy.call(null, 1),
                    fwdSloppy.call(box, 1, 2),
                    fwdSloppy.call(box, 1, 2, 3),
                    fwdSloppy.call(box, 1, 2, 3, 4, 5),
                    fwdCustom.call(box, 4, 5),
                ].join(',');
            }
            targetApply.apply = function (recv, args) { return 'over:' + recv.v + ':' + args.length; };
            out + '|' + fwdCustom.call(box, 4, 5)
            "#,
        )
        .expect("apply arguments");
    assert_eq!(args_out, "10,11,13,16,20,100,101,13,16,20,19|over:10:2");
}
