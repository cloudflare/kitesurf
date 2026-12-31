// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stack-limit recursion cases run on a thread with a 2 MiB stack.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::DefaultHost;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm};

const CASES: &[(&str, &str)] = &[
    (
        "proxy-get",
        r#"let p; p = new Proxy({}, { get() { d++; return p.x; } }); p.x;"#,
    ),
    (
        "proxy-set",
        r#"let p; p = new Proxy({}, { set() { d++; p.x = 1; return true; } }); p.x = 1;"#,
    ),
    (
        "proxy-apply",
        r#"let p; p = new Proxy(function () {}, { apply() { d++; return p(); } }); p();"#,
    ),
    (
        "proxy-construct",
        r#"let p; p = new Proxy(function () {}, { construct() { d++; return new p(); } }); new p();"#,
    ),
    (
        "proxy-has",
        r#"let p; p = new Proxy({}, { has() { d++; return "x" in p; } }); "x" in p;"#,
    ),
    (
        "proxy-own-keys",
        r#"let p; p = new Proxy({}, { ownKeys() { d++; return Object.keys(p); } }); Object.keys(p);"#,
    ),
    (
        "proxy-descriptor",
        r#"let p; p = new Proxy({}, { getOwnPropertyDescriptor() { d++; return Object.getOwnPropertyDescriptor(p, "x"); } }); Object.getOwnPropertyDescriptor(p, "x");"#,
    ),
    (
        "proxy-define",
        r#"let p; p = new Proxy({}, { defineProperty() { d++; Object.defineProperty(p, "x", { value: 1 }); return true; } }); Object.defineProperty(p, "x", { value: 1 });"#,
    ),
    (
        "proxy-delete",
        r#"let p; p = new Proxy({}, { deleteProperty() { d++; return delete p.x; } }); delete p.x;"#,
    ),
    (
        "sort",
        r#"const f = () => { d++; [2, 1].sort(f); }; [2, 1].sort(f);"#,
    ),
    (
        "for-each",
        r#"const l = [1]; const f = () => { d++; l.forEach(f); }; l.forEach(f);"#,
    ),
    (
        "map-for-each",
        r#"const m = new Map([[1, 1]]); const f = () => { d++; m.forEach(f); }; m.forEach(f);"#,
    ),
    (
        "generator-next",
        r#"function* g() { d++; return g().next(); } g().next();"#,
    ),
    (
        "yield-star",
        r#"function* g() { d++; yield* g(); } g().next();"#,
    ),
    (
        "valueOf",
        r#"const o = { valueOf() { d++; return o + 1; } }; o + 1;"#,
    ),
    (
        "toPrimitive",
        r#"const o = { [Symbol.toPrimitive]() { d++; return o + 1; } }; o + 1;"#,
    ),
    (
        "template-toString",
        r#"const o = { toString() { d++; return `${this}`; } }; `${o}`;"#,
    ),
    (
        "array-join-toString",
        r#"const o = { toString() { d++; return [this].join(); } }; [o].join();"#,
    ),
    (
        "ge-valueOf",
        r#"const o = { valueOf() { d++; return this >= 1; } }; o >= 1;"#,
    ),
    (
        "loose-eq-valueOf",
        r#"const o = { valueOf() { d++; return this == 1; } }; o == 1;"#,
    ),
    (
        "regexp-test-toString",
        r#"const o = { toString() { d++; return /a/.test(this); } }; /a/.test(o);"#,
    ),
    (
        "pow-valueOf",
        r#"const o = { valueOf() { d++; return this ** 2; } }; o ** 2;"#,
    ),
    (
        "define-property-key-toString",
        r#"const o = { toString() { d++; Object.defineProperty({}, this, {}); return "a"; } }; Object.defineProperty({}, o, {});"#,
    ),
    (
        "template-toPrimitive",
        r#"const o = { [Symbol.toPrimitive]() { d++; return `${this}`; } }; `${o}`;"#,
    ),
    (
        "pow-toPrimitive",
        r#"const o = { [Symbol.toPrimitive]() { d++; return this ** 2; } }; o ** 2;"#,
    ),
    (
        "bigint-valueOf",
        r#"const o = { valueOf() { d++; return BigInt(this); } }; BigInt(o);"#,
    ),
    (
        "computed-key-toString",
        r#"const o = { toString() { d++; return o[this]; } }; o[o];"#,
    ),
    (
        "mixed-conversion",
        r#"const o = { toString() { d++; return Number(this); }, valueOf() { d++; return `${this}`; } }; `${o}`;"#,
    ),
    (
        "regexp-exec-custom",
        r#"const r = { exec() { d++; return /a/.test.call(r, "a"); } }; /a/.test.call(r, "a");"#,
    ),
    (
        "getter",
        r#"const o = { get x() { d++; return o.x; } }; o.x;"#,
    ),
    (
        "toJSON",
        r#"const o = { toJSON() { d++; return JSON.stringify(o); } }; JSON.stringify(o);"#,
    ),
    (
        "array-from-length",
        r#"let a; a = { length: { valueOf() { d++; return Array.from(a); } } }; Array.from(a);"#,
    ),
    (
        "filter-callback",
        r#"function f() { d++; return [1].filter(f)[0]; } [1].filter(f);"#,
    ),
    (
        "find-callback",
        r#"function f() { d++; return [1].find(f); } [1].find(f);"#,
    ),
    (
        "json-replacer",
        r#"const r = (k, v) => { d++; return JSON.stringify({ a: 1 }, r); }; JSON.stringify({ a: 1 }, r);"#,
    ),
    (
        "tagged-template",
        r#"function t() { d++; return t`x`; } t`x`;"#,
    ),
    (
        "reflect-apply",
        r#"function f() { d++; return Reflect.apply(f, null, []); } Reflect.apply(f, null, []);"#,
    ),
    (
        "array-from-callback",
        r#"function f() { d++; return Array.from([1], f)[0]; } Array.from([1], f);"#,
    ),
    (
        "replace",
        r#"const o = { toString() { d++; return "x".replace(/x/, () => o.toString()); } }; o.toString();"#,
    ),
    (
        "reflect-construct",
        r#"class C { constructor() { d++; Reflect.construct(C, [], C); } } new C();"#,
    ),
    (
        "concat-length-getter",
        r#"let o = { [Symbol.isConcatSpreadable]: true, get length() { d++; return [].concat(o).length; } }; [].concat(o);"#,
    ),
    (
        "concat-elem-getter",
        r#"let o = { [Symbol.isConcatSpreadable]: true, length: 1, get 0() { d++; return [].concat(o); } }; [].concat(o);"#,
    ),
    (
        "flat-elem-getter",
        r#"let o = { length: 1, get 0() { d++; return Array.prototype.flat.call(o, Infinity); } }; Array.prototype.flat.call(o, Infinity);"#,
    ),
    (
        "to-locale-string-elem-getter",
        r#"function f() { d++; return Array.prototype.toLocaleString.call({ length: 1, get 0() { return f(); } }); } f();"#,
    ),
    (
        "json-stringify-getter",
        r#"let o = { get x() { d++; return JSON.stringify(o); } }; JSON.stringify(o);"#,
    ),
    (
        "json-stringify-replacer-array-getter",
        r#"let o = { get x() { d++; return JSON.stringify(o, ["x"]); } }; JSON.stringify(o, ["x"]);"#,
    ),
    (
        "bound-new",
        r#"let b; function F() { d++; new b(); } b = F.bind(null); new b();"#,
    ),
    (
        "super",
        r#"class A { constructor() { d++; new B(); } } class B extends A { constructor() { super(); } } new B();"#,
    ),
    (
        "bound-call",
        r#"let b; function f() { d++; return b(); } b = f.bind(null); b();"#,
    ),
    (
        "iterator-next",
        r#"let it; it = { next() { d++; return it.next(); } }; it.next();"#,
    ),
    (
        "direct-eval-local",
        r#"function f() { d++; return eval("f()"); } f();"#,
    ),
    (
        "direct-eval-global",
        r#"globalThis.__d = 0; function f() { d++; globalThis.__d = d; return eval("f()"); } f();"#,
    ),
    ("plain", r#"function f() { d++; return f(); } f();"#),
];

const ASYNC_CASES: &[(&str, &str)] = &[
    (
        "async-before-await",
        r#"async function f() { d++; return f(); } await f();"#,
    ),
    (
        "async-generator-next",
        r#"async function* g() { d++; yield g().next(); } await g().next();"#,
    ),
];

fn eval_string(realm: &mut Realm, host: &mut DefaultHost, source: &str) -> String {
    let value = realm.vm.eval_source(source, host).expect("eval");
    crate::finish_job(&mut realm.vm, host, value, 32_768).expect("jobs");
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, host, value)
        .expect("string value");
    realm
        .vm
        .heap
        .strings
        .to_rust_string_lossy(text.as_string().expect("string"))
}

fn check_state(vm: &Vm, depth: u32, weight: u32, frames: usize, name: &str) {
    assert_eq!(vm.native_depth, depth, "{name}: native_depth");
    assert_eq!(vm.stack_weight, weight, "{name}: stack_weight");
    assert_eq!(vm.frames.len(), frames, "{name}: frames");
}

fn run_case(realm: &mut Realm, host: &mut DefaultHost, name: &str, body: &str) {
    let before_depth = realm.vm.native_depth;
    let before_weight = realm.vm.stack_weight;
    let before_frames = realm.vm.frames.len();
    let source = String::new()
        + r#"(function(){ let d = 0; try { "#
        + body
        + r#" return "returned:d=" + d; } catch (e) { return "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message); } })()"#;
    let outcome = eval_string(realm, host, &source);
    assert!(
        outcome.starts_with("caught:RangeError:"),
        "{name}: {outcome}"
    );
    check_state(&realm.vm, before_depth, before_weight, before_frames, name);
    let working = eval_string(realm, host, "[1, 2].map((x) => x * 2).join()");
    assert_eq!(working, "2,4", "{name}: page still works");
}

fn run_cases() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    for &(name, body) in CASES {
        // These two nest as deep as calls do. The gc_zeal build collects for each of the
        // thousands of suspended generators, which takes minutes and tests nothing else.
        let slow = matches!(name, "generator-next" | "yield-star");
        if slow && cfg!(feature = "gc_zeal") {
            continue;
        }
        run_case(&mut realm, &mut host, name, body);
    }
    for &(name, body) in ASYNC_CASES {
        // No-await async calls nest to MAX_CALL_DEPTH; collecting per promise under gc_zeal
        // takes minutes without testing anything beyond the non-zeal build.
        if name == "async-before-await" && cfg!(feature = "gc_zeal") {
            continue;
        }
        run_async_case(&mut realm, &mut host, name, body);
    }
    let depth = if cfg!(feature = "gc_zeal") { 600 } else { 5000 };
    for (name, expr) in [
        ("join-nested", "a.join()"),
        ("to-string-nested", "a.toString()"),
        ("string-array-nested", "String(a)"),
        ("template-array-nested", "`${a}`"),
        ("plus-array-nested", "\"\" + a"),
    ] {
        let body = format!("let a = 1; for (let i = 0; i < {depth}; i++) a = [a]; {expr};");
        run_case(&mut realm, &mut host, name, &body);
    }
}

fn run_async_case(realm: &mut Realm, host: &mut DefaultHost, name: &str, body: &str) {
    let before_depth = realm.vm.native_depth;
    let before_weight = realm.vm.stack_weight;
    let before_frames = realm.vm.frames.len();
    let source = String::new()
        + r#"(function(){ let d = 0; globalThis.__result = "pending"; (async function(){ try { "#
        + body
        + r#" globalThis.__result = "returned:d=" + d; } catch (e) { globalThis.__result = "caught:" + (e && e.name) + ":d=" + d; } })(); return "started"; })()"#;
    let started = eval_string(realm, host, &source);
    assert_eq!(started, "started");
    let outcome = eval_string(realm, host, "globalThis.__result");
    assert!(
        outcome.starts_with("caught:RangeError:"),
        "{name}: {outcome}"
    );
    check_state(&realm.vm, before_depth, before_weight, before_frames, name);
    let working = eval_string(realm, host, "[1, 2].map((x) => x * 2).join()");
    assert_eq!(working, "2,4", "{name}: page still works");
}

#[test]
fn property_accessors_charge_three_stack_units() {
    fn probe(
        vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Ok(Value::from_i32(vm.stack_weight as i32))
    }
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let atom = realm.vm.intern("probe");
    let value = realm.vm.register_native(atom, probe as NativeFnPtr);
    realm.vm.declare_global(atom, value, true);
    // Plain `Reflect.get(o, "x")` runs in-loop with zero native stack growth; pass a
    // primitive receiver so the sloppy getter exercises `get_on_object_with`'s weight.
    let source = r#"
        const o = {
          get x() { return probe(); },
          set y(v) { globalThis.__w = probe(); },
        };
        const p = Object.create(o);
        const w1 = Reflect.get(o, "x", 1);
        Object.assign(o, { y: 1 });
        const w2 = globalThis.__w;
        Object.assign(p, { y: 1 });
        const w3 = globalThis.__w;
        Reflect.set(o, "y", 1);
        const w4 = globalThis.__w;
        [w1, w2, w3, w4].join(",")
    "#;
    assert_eq!(eval_string(&mut realm, &mut host, source), "3,3,3,3");
}

#[test]
fn coercion_calls_charge_default_stack_weight() {
    fn probe(
        vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Ok(Value::from_i32(vm.stack_weight as i32))
    }
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let atom = realm.vm.intern("probe");
    let value = realm.vm.register_native(atom, probe as NativeFnPtr);
    realm.vm.declare_global(atom, value, true);
    let source = r#"
        const weights = [];
        const record = () => { weights.push(probe()); };
        const a = { toString() { record(); return "a"; } };
        `${a}`;
        [a].join();
        const b = { valueOf() { record(); return 1; } };
        b >= 1;
        b == 1;
        const c = { toString() { record(); return "a"; } };
        /a/.test(c);
        const d = { valueOf() { record(); return 2; } };
        d ** 2;
        const e = { toString() { record(); return "a"; } };
        Object.defineProperty({}, e, {});
        const f = { [Symbol.toPrimitive]() { record(); return 2; } };
        f ** 2;
        weights.join(",") + ":" + probe()
    "#;
    assert_eq!(
        eval_string(&mut realm, &mut host, source),
        "5,5,5,5,5,5,5,5:0"
    );
}

#[test]
fn recursion_cases_throw_and_restore_state_on_small_stack() {
    let thread = std::thread::Builder::new()
        .name("wind-stack-limit".to_owned())
        .stack_size(2 * 1024 * 1024)
        .spawn(run_cases)
        .expect("spawn stack-limit thread");
    thread.join().expect("stack-limit thread panicked");
}

#[test]
fn array_like_collection_does_not_reprice_nested_callbacks() {
    let thread = std::thread::Builder::new()
        .name("wind-array-like-depth".to_owned())
        .stack_size(2 * 1024 * 1024)
        .spawn(run_array_like_depth)
        .expect("spawn array-like depth thread");
    thread.join().expect("array-like depth thread panicked");
}

fn run_array_like_depth() {
    fn probe(
        vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Ok(Value::from_i32(vm.stack_weight as i32))
    }
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let atom = realm.vm.intern("probe");
    let value = realm.vm.register_native(atom, probe as NativeFnPtr);
    realm.vm.declare_global(atom, value, true);
    let source = r#"
        const inner = { valueOf() { return probe(); } };
        const top = inner + 1;
        globalThis.__w = 0;
        const o = { length: { valueOf() { globalThis.__w = inner + 1; return 0; } } };
        Array.from(o);
        function r(n) {
            if (n <= 0) return 0;
            const t = { valueOf() { return r(n - 1); } };
            return t + 1;
        }
        function ok(fn, n) {
            try { fn(n); return true; } catch (e) {
                if (e instanceof RangeError) return false;
                throw e;
            }
        }
        function maxDepth(inside) {
            let lo = 0, hi = 2048;
            while (lo < hi) {
                const mid = (lo + hi + 1) >> 1;
                let good;
                if (inside) {
                    const a = { length: { valueOf() { r(mid); return 0; } } };
                    good = ok(function () { Array.from(a); }, 0);
                } else {
                    good = ok(r, mid);
                }
                if (good) lo = mid; else hi = mid - 1;
            }
            return lo;
        }
        [top, globalThis.__w, maxDepth(false), maxDepth(true), probe()].join(",")
    "#;
    let outcome = eval_string(&mut realm, &mut host, source);
    let fields: Vec<i32> = outcome
        .split(',')
        .map(|field| field.parse().expect("number"))
        .collect();
    assert_eq!(fields.len(), 5, "{outcome}");
    let (top, inside, top_depth, inside_depth, after) =
        (fields[0], fields[1], fields[2], fields[3], fields[4]);
    let expected_delta = (crate::builtins::array::from::ARRAY_LIKE_WEIGHT - 1
        + crate::vm::DEFAULT_CALL_STACK_WEIGHT) as i32;
    assert_eq!(
        inside - top,
        expected_delta,
        "array-like charge must not reprice nested calls: {outcome}"
    );
    assert!(
        top_depth - inside_depth <= 8,
        "nested callback recursion keeps its depth: {outcome}"
    );
    assert_eq!(after, 0, "charge is released: {outcome}");
}
