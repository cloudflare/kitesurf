// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stack-limit recursion cases run on a thread with a 2 MiB stack.

use std::cell::Cell;
use std::hint::black_box;

use crate::DefaultHost;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::Value;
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
        r#"const f = () => { d++; [1].forEach(f); }; [1].forEach(f);"#,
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
    crate::finish_job(&mut realm.vm, host, value, 4096).expect("jobs");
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

/// Ways in which a built-in or an operator calls a function. Each `f(k)` calls `f(k - 1)` from
/// inside of one, so the first call nests as many of them as `k` says.
const NESTED: &[(&str, &str)] = &[
    (
        "forEach",
        "let v; [1].forEach(() => { v = f(k - 1) }); return v",
    ),
    ("map", "return [1].map(() => f(k - 1))[0]"),
    (
        "filter",
        "let v; [1].filter(() => { v = f(k - 1); return true }); return v",
    ),
    (
        "find",
        "let v; [1].find(() => { v = f(k - 1); return true }); return v",
    ),
    (
        "some",
        "let v; [1].some(() => { v = f(k - 1); return true }); return v",
    ),
    (
        "every",
        "let v; [1].every(() => { v = f(k - 1); return true }); return v",
    ),
    ("reduce", "return [1].reduce(() => f(k - 1), 0)"),
    (
        "sort",
        "let v; [2, 1].sort(() => { v = f(k - 1); return 0 }); return v",
    ),
    (
        "Map forEach",
        "let v; new Map([[1, 1]]).forEach(() => { v = f(k - 1) }); return v",
    ),
    ("getter", "return { get x() { return f(k - 1) } }.x"),
    ("valueOf", "return { valueOf() { return f(k - 1) } } + 0"),
    (
        "Reflect.apply",
        "return Reflect.apply(() => f(k - 1), null, [])",
    ),
    (
        "bound function in forEach",
        "let v; [1].forEach(function (a) { v = f(k - a) }.bind(null, 1)); return v",
    ),
    (
        "bound function in Reflect.apply",
        "return Reflect.apply(function (a) { return f(k - a) }.bind(null, 1), null, [])",
    ),
    (
        "bound getter",
        "return Object.defineProperty({}, 'x', { get: function (a) { return f(k - a) }.bind(null, 1) }).x",
    ),
    (
        "setter",
        "let v; ({ set x(a) { v = f(k - a) } }).x = 1; return v",
    ),
    ("reduceRight", "return [1].reduceRight(() => f(k - 1), 0)"),
    ("flatMap", "return [1].flatMap(() => f(k - 1))[0]"),
    ("Array.from", "return Array.from([1], () => f(k - 1))[0]"),
    (
        "map of a typed array",
        "return new Int8Array(1).map(() => f(k - 1))[0]",
    ),
    (
        "filter of a typed array",
        "let v; new Int8Array(1).filter(() => { v = f(k - 1) }); return v",
    ),
    ("replace", "return +'x'.replace('x', () => f(k - 1))"),
    (
        "toJSON",
        "return +JSON.stringify({ toJSON() { return f(k - 1) } })",
    ),
    ("replacer", "return +JSON.stringify(0, () => f(k - 1))"),
    ("reviver", "return JSON.parse('0', () => f(k - 1))"),
    (
        "Object.assign",
        "return Object.assign({}, { get x() { return f(k - 1) } }).x",
    ),
    ("spread", "return { ...{ get x() { return f(k - 1) } } }.x"),
    (
        "Reflect.construct",
        "return Reflect.construct(function () { this.v = f(k - 1) }, []).v",
    ),
];

thread_local! {
    static DEEPEST: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
}

/// Notes how much of the limit is in use. The frames of a test build are too large to nest this
/// deep within the budget, so it also hides those so far, which leaves the fixed weights.
fn enter_level(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let used = (vm.native_depth, vm.stack_weight);
    DEEPEST.with(|deepest| deepest.set(deepest.get().max(used)));
    if vm.native_depth > 0 {
        let probe = 0u8;
        vm.stack_base = black_box(&raw const probe as usize);
    }
    Ok(Value::UNDEFINED)
}

/// A realm with the function `enter`, which each level of a test calls.
fn realm_with_levels() -> Realm {
    let mut realm = Realm::new_unshared().expect("realm");
    let atom = realm.vm.intern("enter");
    let enter = realm.vm.register_native(atom, enter_level);
    realm.vm.declare_global(atom, enter, true);
    DEEPEST.with(|deepest| deepest.set((0, 0)));
    realm
}

fn nest_callbacks() {
    // The gc_zeal build collects for each object, and all levels are alive at that time.
    // This many are enough to find a value that has no root.
    let depth: u32 = if cfg!(feature = "gc_zeal") { 32 } else { 512 };
    for (name, body) in NESTED {
        let mut realm = realm_with_levels();
        let source = format!(
            "(() => {{ const f = (k) => {{ enter(); if (k === 0) return 1; {body} }}; return f({depth}) }})()"
        );
        let outcome = eval_string(&mut realm, &mut DefaultHost, &source);
        assert_eq!(outcome, "1", "{name}");
        // Each level may only cost one unit.
        // With two, the limit would end the recursion after half as many.
        assert_eq!(DEEPEST.with(Cell::get), (depth, depth), "{name}");
        check_state(&realm.vm, 0, 0, 0, name);
    }
}

/// The page can nest 512 callbacks. In Wasm this also needs small frames, which only the test
/// `stack-limit.e2e.test.ts` can see.
#[test]
fn callbacks_nest_as_deep_as_the_limit_says() {
    let thread = std::thread::Builder::new()
        .name("wind-nested-callbacks".to_owned())
        .stack_size(256 * 1024 * 1024)
        .spawn(nest_callbacks)
        .expect("spawn nested-callbacks thread");
    thread.join().expect("nested-callbacks thread panicked");
}

fn collect_everything(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn collect_at_the_deepest_level() {
    let zeal = cfg!(feature = "gc_zeal");
    let (depth, garbage) = if zeal { (32, 100) } else { (512, 100_000) };
    let mut realm = realm_with_levels();
    let atom = realm.vm.intern("collect");
    let collect = realm.vm.register_native(atom, collect_everything);
    realm.vm.declare_global(atom, collect, true);
    let before = realm.vm.heap.gc_count();
    let source = format!(
        "(() => {{ const f = (k) => {{ enter(); const own = {{ k }}; let sum = 0;
            if (k > 0) {{ [1].forEach(() => {{ sum = f(k - 1) }}); return sum + own.k }}
            collect();
            for (let i = 0; i < {garbage}; i++) sum = {{ i }}.i;
            collect();
            return sum }};
        return f({depth}) }})()"
    );
    let outcome = eval_string(&mut realm, &mut DefaultHost, &source);
    let expected = garbage - 1 + depth * (depth + 1) / 2;
    assert_eq!(outcome, expected.to_string());
    assert_eq!(DEEPEST.with(Cell::get), (depth, depth));
    // Two of them were asked for, and the garbage is too much to do without another one.
    assert!(realm.vm.heap.gc_count() > before + 2);
    check_state(&realm.vm, 0, 0, 0, "collection");
}

#[test]
fn collections_run_on_top_of_the_deepest_level() {
    let thread = std::thread::Builder::new()
        .name("wind-nested-collection".to_owned())
        .stack_size(256 * 1024 * 1024)
        .spawn(collect_at_the_deepest_level)
        .expect("spawn nested-collection thread");
    thread.join().expect("nested-collection thread panicked");
}
