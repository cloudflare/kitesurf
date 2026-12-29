// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stack-limit recursion cases run on a thread with a 2 MiB stack.

use crate::DefaultHost;
use crate::realm::Realm;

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


fn eval_string(realm: &mut Realm, host: &mut DefaultHost, source: &str) -> String {
    let value = realm.vm.eval_source(source, host).expect("eval");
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
        run_case(&mut realm, &mut host, name, body);
    }
    let before_depth = realm.vm.native_depth;
    let before_weight = realm.vm.stack_weight;
    let before_frames = realm.vm.frames.len();
    let source = String::new()
        + r#"(function(){ let d = 0; globalThis.__result = "pending"; (async function(){ try { "#
        + r#" globalThis.__result = "returned:d=" + d; } catch (e) { globalThis.__result = "caught:" + (e && e.name) + ":d=" + d; } })(); return "started"; })()"#;
    assert_eq!(started, "started");
    assert!(
        outcome.starts_with("caught:RangeError:"),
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
    assert_eq!(
        inside - top,
        crate::builtins::array::from::ARRAY_LIKE_WEIGHT as i32,
        "array-like charge must not reprice nested calls: {outcome}"
    );
    assert!(
        top_depth - inside_depth <= 8,
        "nested callback recursion keeps its depth: {outcome}"
    );
    assert_eq!(after, 0, "charge is released: {outcome}");
}
