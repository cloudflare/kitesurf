// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stack-limit recursion cases run on a thread with a 2 MiB stack.

use crate::DefaultHost;
use crate::realm::Realm;
use crate::vm::Vm;

const CASES: &[(&str, &str)] = &[
    (
        "proxy-get",
        r#"let p; p = new Proxy({}, { get() { d++; return p.x; } }); p.x;"#,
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
    let mut realm = Realm::new_unshared().expect("realm");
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
fn recursion_cases_throw_and_restore_state_on_small_stack() {
    let thread = std::thread::Builder::new()
        .name("wind-stack-limit".to_owned())
        .stack_size(2 * 1024 * 1024)
        .spawn(run_cases)
        .expect("spawn stack-limit thread");
    thread.join().expect("stack-limit thread panicked");
}
