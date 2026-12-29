// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! VM first-call compilation, lifetime rules, and hookup tests.
use std::cell::RefCell;
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use super::*;
use crate::compiler::bytecode::{ChunkFlags, ChunkStorage, Entry};
use crate::compiler::{evict_chunk, restore_chunk};
use crate::error::ErrorKind;
use crate::heap::SlabClass;
use crate::host::{CodeStore as SwapStore, HostHooks};
use crate::realm::Realm;
use crate::value::{ChunkId, ShapeId, Value};
use crate::vm::NativeFnPtr;
use crate::{DefaultHost, Engine};
fn lazy_engine() -> Engine {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    engine
}
fn lazy_realm() -> Realm {
    let mut realm = Realm::new().expect("realm");
    realm.vm.enable_lazy_compilation_forced();
    realm
}
fn value_text(vm: &mut Vm, value: Value) -> String {
    let text =
        crate::vm::ops::to_string_value_with_host(vm, &mut DefaultHost, value).expect("stringify");
    let id = text.as_string().expect("string");
    vm.heap.strings.to_rust_string_lossy(id)
}
#[derive(Default)]
struct MemStore {
    entries: RefCell<Vec<Option<Vec<u8>>>>,
}
impl SwapStore for MemStore {
    fn min_bytes(&self) -> usize {
        1
    }
    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.borrow_mut();
        entries.push(Some(bytes.to_vec()));
        Some(entries.len() as u32)
    }
    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.borrow();
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        if offset + len > bytes.len() {
            return false;
        }
        out.clear();
        out.extend_from_slice(&bytes[offset..offset + len]);
        true
    }
    fn release(&self, _key: u32, _len: usize) {}
}
fn stub_chunk(vm: &Vm) -> ChunkId {
    for raw in 1..=vm.chunks.len() as u32 {
        let id = ChunkId(core::num::NonZeroU32::new(raw).expect("chunk"));
        if vm
            .chunks
            .get(id)
            .is_some_and(|chunk| matches!(chunk.storage, ChunkStorage::Lazy(_)))
        {
            return id;
        }
    }
    panic!("missing lazy stub chunk");
}
/// The deferred function that captures a variable. Tests give it a wrong plan, which is the
/// only way to make the compilation of parsed code fail.
fn capturing_entry(vm: &Vm) -> u32 {
    vm.lazy_store
        .entries
        .iter()
        .enumerate()
        .position(|(index, entry)| {
            entry.is_live() && vm.lazy_store.plan_len_of(index as u32, entry) > 0
        })
        .expect("holder entry") as u32
}
fn declare_native(engine: &mut Engine, name: &str, function: NativeFnPtr) {
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern(name);
    let value = vm.register_native(atom, function);
    vm.declare_global(atom, value, true);
}
/// Each case has an engine to itself, because the first call of its functions is the one that
/// matters.
fn check(natives: &[(&str, NativeFnPtr)], cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        for mut engine in [Engine::new().expect("engine"), lazy_engine()] {
            for &(name, function) in natives {
                declare_native(&mut engine, name, function);
            }
            let lazy = engine.realm().vm.lazy_compilation_enabled();
            let actual = engine
                .eval_script(source)
                .unwrap_or_else(|error| error.to_string());
            assert_eq!(actual, *expected, "lazy {lazy}: {source}");
        }
    }
}
/// Makes the first call of the function that captures a variable fail, and returns its script.
/// The chunks that this call has added until then are dropped.
fn break_plan(vm: &mut Vm) -> u32 {
    let (id, script) = vm
        .lazy_store
        .entries
        .iter()
        .enumerate()
        .find_map(|(index, entry)| {
            let id = index as u32;
            (entry.is_live() && vm.lazy_store.plan_len_of(id, entry) > 0)
                .then(|| (id, vm.lazy_store.script_of(id, entry)))
        })
        .expect("entry");
    vm.lazy_store.set_plan_len(id, 0);
    script
}
/// Runs `source` with an object `o` that a script uses as a map. Such an object has no shape,
/// so nothing keeps the name of a property that was deleted.
fn lazy_engine_with_map(source: &str) -> Engine {
    let mut engine = lazy_engine();
    let map = "var o = {}; for (let i = 0; i < 40; i++) o['many' + i] = i;";
    engine
        .eval_script(&format!("{map} {source}"))
        .expect("setup");
    engine
}
/// Frees the names that nothing mentions, and gives the place of `name` to another one. A
/// string that still trusted its old atom would then find the wrong property.
fn recycle(engine: &mut Engine, name: &str) {
    let vm = &mut engine.realm_mut().vm;
    let freed = vm.atoms.find(name).expect("known name");
    assert!(vm.reclaim_atoms(0) > 0);
    assert_eq!(vm.atoms.resolve(freed), None);
    // The script needs names of its own, such as `this`, and would give them the free places if
    // these did not exist by then.
    for index in 0..500 {
        vm.atoms.intern(&format!("fill{index}"));
    }
    let fill = "for (let i = 0; i < 500; i++) o['fill' + i] = 'wrong'";
    engine.eval_script(fill).expect("fill");
    let taken = engine.realm().vm.atoms.resolve(freed);
    assert!(
        taken.is_some_and(|text| text.starts_with("fill")),
        "{taken:?}"
    );
}
#[test]
fn first_call_paths_compile_once() {
    let mut engine = lazy_engine();
    let source = "
        var log = [];
        function f(a) { log.push('f'); return a + 1 }
        function F(v) { log.push('F'); this.v = v }
        var o = { m: function () { log.push('m'); return 4 } };
        var bound = f.bind(null, 1);
        [f(1), new F(2).v, f.call(null, 3), f.apply(null, [4]), bound(),
         o.m(), f.length, F.name].join(',')
    ";
    assert_eq!(
        engine.eval_script(source).expect("first calls"),
        "2,2,4,5,2,4,1,F"
    );
    let (created, compiled, _bytes) = engine.realm().vm.lazy_run_stats();
    assert!(created >= 3, "created {created}");
    assert!(compiled >= 3, "compiled {compiled}");
    assert_eq!(engine.eval_script("f(10)").expect("second call"), "11");
    let (_, compiled_after, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!(compiled_after, compiled);
    let mut realm = lazy_realm();
    let value = realm
        .vm
        .eval_source(
            "var cb = function (v) { return v * 2 }; cb",
            &mut DefaultHost,
        )
        .expect("define callback");
    let object = value.as_object().expect("closure");
    let out = realm
        .vm
        .call_value(
            Value::from_object(object),
            Value::UNDEFINED,
            &[Value::from_i32(21)],
            &mut DefaultHost,
        )
        .expect("host callback");
    assert_eq!(out.as_i32(), Some(42));
    let (_, compiled, _) = realm.vm.lazy_run_stats();
    assert!(compiled >= 1);
}
#[test]
fn arguments_and_registers_match_eager() {
    let mut engine = lazy_engine();
    engine
        .eval_script("function f(a, b, c) { return [a, b, c, arguments.length].join(',') }")
        .expect("define");
    assert_eq!(engine.eval_script("f(1)").expect("one arg"), "1,,,1");
    assert_eq!(
        engine.eval_script("f(1, 2, 3, 4)").expect("four args"),
        "1,2,3,4"
    );
}
#[test]
fn compile_error_repeats_and_keeps_source() {
    let mut engine = lazy_engine();
    engine
        .eval_script(
            "var holder; \
             function make() { let secret = 41; holder = function () { return secret } } \
             make(); 'ready'",
        )
        .expect("setup");
    let script = break_plan(&mut engine.realm_mut().vm);
    let error = engine
        .realm_mut()
        .vm
        .eval_source("holder()", &mut DefaultHost)
        .expect_err("first call fails");
    assert_eq!(error.message, "lazy upvalue plan missed capture");
    let vm = &mut engine.realm_mut().vm;
    assert!(vm.lazy_store.script_source(script).is_some());
    let caught = engine
        .eval_script("try { holder() } catch (e) { e.message }")
        .expect("caught");
    assert_eq!(caught, "lazy upvalue plan missed capture");
    assert_eq!(engine.eval_script("1 + 1").expect("recovers"), "2");
}
#[test]
fn reclaim_atoms_keeps_deferred_binding_atoms() {
    let mut engine = lazy_engine();
    engine
        .eval_script(
            "function outer() { let uniqueDeferredName = 41; \
             return function () { return uniqueDeferredName + 1 } } var fn = outer();",
        )
        .expect("setup");
    let reclaimed = engine.realm_mut().vm.reclaim_atoms(0);
    assert!(reclaimed > 0, "expected atoms to be reclaimed");
    assert_eq!(engine.eval_script("fn()").expect("call"), "42");
}
#[test]
fn a_first_call_and_a_string_agree_on_a_name_that_was_freed() {
    let mut engine = lazy_engine_with_map(
        "var key = ['late', 'name'].join('_'); o[key] = 1; delete o[key]; \
         function late(p) { return p.late_name } 0",
    );
    recycle(&mut engine, "late_name");
    let source = "[typeof o[key], key in o, typeof late(o), o[key] = 3, late(o), o[key]].join()";
    assert_eq!(
        engine.eval_script(source).expect("first call"),
        "undefined,false,undefined,3,3,3"
    );
}
#[test]
fn an_evicted_chunk_and_a_string_agree_on_a_name() {
    let mut engine = lazy_engine_with_map(
        "var key = ['stored', 'name'].join('_'), gone = ['other', 'name'].join('_'); \
         o[key] = o[gone] = 1; delete o[key]; delete o[gone]; \
         function read(p) { return p.stored_name } 0",
    );
    let stub = stub_chunk(&engine.realm().vm);
    assert_eq!(
        engine.eval_script("typeof read(o)").expect("call"),
        "undefined"
    );
    let store = MemStore::default();
    let vm = &mut engine.realm_mut().vm;
    assert!(evict_chunk(&mut vm.chunks, &vm.frames, stub, &store).expect("evict"));
    let kept = vm.atoms.find("stored_name");
    assert!(kept.is_some());
    recycle(&mut engine, "other_name");
    assert_eq!(engine.realm().vm.atoms.find("stored_name"), kept);
    engine
        .eval_script("o[key] = 7; o[gone] = 8")
        .expect("write");
    let vm = &mut engine.realm_mut().vm;
    restore_chunk(&mut vm.chunks, stub, &store).expect("restore");
    let source = "[read(o), o[key], o[gone], o.other_name].join()";
    assert_eq!(engine.eval_script(source).expect("read"), "7,7,8,8");
}
#[test]
fn a_string_forgets_a_name_that_only_a_dropped_chunk_mentioned() {
    let mut engine = lazy_engine_with_map(
        "var key = ['dropped', 'name'].join('_'), holder; \
         function make() { let secret = 41; \
             holder = function (p) { return secret + p.dropped_name } } make(); 0",
    );
    break_plan(&mut engine.realm_mut().vm);
    let failing = "try { holder(o) } catch (e) { o[key] = 1; delete o[key]; e.message }";
    assert_eq!(
        engine.eval_script(failing).expect("caught"),
        "lazy upvalue plan missed capture"
    );
    recycle(&mut engine, "dropped_name");
    let source = "o[key] = 3; [o[key], o.dropped_name, key in o].join()";
    assert_eq!(engine.eval_script(source).expect("read"), "3,3,true");
}
#[test]
fn source_url_reaches_compiled_and_nested_chunks() {
    let source = "function outer() { return function inner() { throw new Error('boom') } } \
                  var fn = outer(); try { fn() } catch (e) { e.stack }";
    let url = "https://example.test/lazy.js";
    let mut eager = Realm::new().expect("eager");
    let expected = eager
        .vm
        .eval_source_named(&mut DefaultHost, source, Some(url))
        .expect("eager");
    let expected = value_text(&mut eager.vm, expected);
    let mut lazy = lazy_realm();
    let actual = lazy
        .vm
        .eval_source_named(&mut DefaultHost, source, Some(url))
        .expect("lazy");
    let actual = value_text(&mut lazy.vm, actual);
    assert!(expected.contains(url), "eager stack: {expected}");
    assert_eq!(actual, expected);
    assert!(actual.contains(url), "lazy stack: {actual}");
}
#[test]
fn swap_skips_stubs_and_evicts_compiled_chunks() {
    let mut engine = lazy_engine();
    engine
        .eval_script("function f() { return 7 } 0")
        .expect("define");
    let vm = &mut engine.realm_mut().vm;
    let stub = stub_chunk(vm);
    let store = MemStore::default();
    assert!(!evict_chunk(&mut vm.chunks, &vm.frames, stub, &store).expect("stub evict"));
    assert_eq!(engine.eval_script("f()").expect("call"), "7");
    let vm = &mut engine.realm_mut().vm;
    assert!(evict_chunk(&mut vm.chunks, &vm.frames, stub, &store).expect("compiled evict"));
    restore_chunk(&mut vm.chunks, stub, &store).expect("restore");
    assert_eq!(engine.eval_script("f()").expect("again"), "7");
}
#[test]
fn metadata_and_stacks_match_eager() {
    let cases = [
        "[ (function (a, b = 1, ...r) {}).length, (function f(a, b) {}).name, \
           String(function g() { return 1 }) ].join('|')",
        "function f(a) { return a } [f.length, f.name, String(f)].join('|')",
        "var f = function () { return 1 }; String(f)",
        "function f() { throw new Error('boom') } try { f() } catch (e) { e.stack }",
        "var f = function () { throw new Error('anon') }; \
         try { f() } catch (e) { e.stack }",
    ];
    for source in cases {
        let mut eager = Engine::new().expect("eager");
        let mut lazy = lazy_engine();
        let expected = eager.eval_script(source).expect("eager eval");
        let actual = lazy.eval_script(source).expect("lazy eval");
        assert_eq!(actual, expected, "source {source}");
    }
    let bad = "var f = function () { return (1; }";
    let mut eager = Engine::new().expect("eager");
    let mut lazy = lazy_engine();
    let eager_error = eager.eval_script(bad).expect_err("eager syntax");
    let lazy_error = lazy.eval_script(bad).expect_err("lazy syntax");
    assert_eq!(lazy_error.kind, eager_error.kind);
    assert_eq!(lazy_error.message, eager_error.message);
    assert_eq!(lazy_error.span, eager_error.span);
}
#[test]
fn deep_recursion_first_call_uses_normal_stack_error() {
    let source = "function f(n) { if (n === 0) return 0; return f(n - 1) } f(20000)";
    let mut eager = Engine::new().expect("eager");
    let eager_error = eager.eval_script(source).expect_err("eager recursion");
    let mut lazy = lazy_engine();
    let lazy_error = lazy.eval_script(source).expect_err("lazy recursion");
    assert_eq!(lazy_error.kind, ErrorKind::RangeError);
    assert_eq!(lazy_error.kind, eager_error.kind);
    assert_eq!(lazy_error.message, eager_error.message);
    assert_eq!(lazy.eval_script("1 + 1").expect("recovers"), "2");
}
#[test]
fn long_sums_and_chains_do_not_exhaust_the_stack() {
    let sum = "+x".repeat(30_000);
    let calls = ".add(x)".repeat(200);
    let source = format!(
        "var x = 1, total = {{ n: 0, add(v) {{ this.n += v; return this }} }}; \
         function f() {{ return 0{sum} }} function g() {{ return total{calls}.n }} [f(), g()].join()"
    );
    let chain = format!(
        "function h() {{ return x{} }} typeof h",
        ".a".repeat(30_000)
    );
    let run = move || {
        let mut lazy = lazy_engine();
        let values = lazy.eval_script(&source).expect("sum and calls");
        (values, lazy.eval_script(&chain).is_ok())
    };
    let thread = std::thread::Builder::new().stack_size(1024 * 1024);
    let result = thread.spawn(run).expect("spawn").join().expect("join");
    assert_eq!(result, ("30000,200".to_owned(), true));
}
#[test]
fn finalization_callback_first_call_runs() {
    let mut engine = lazy_engine();
    engine
        .eval_script(
            "var log = []; \
             var registry = new FinalizationRegistry(function (held) { log.push(held) }); \
             (function () { registry.register({}, 'cleanup') })();",
        )
        .expect("register");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine.eval_script("0").expect("checkpoint");
    assert_eq!(engine.eval_script("log.join()").expect("log"), "cleanup");
}
#[test]
fn generator_new_getter_to_primitive_and_promise_calls_run_stubs() {
    let mut engine = lazy_engine();
    assert_eq!(
        engine
            .eval_script("function* g() { yield f() } function f() { return 41 } g().next().value")
            .expect("generator"),
        "41"
    );
    assert_eq!(
        engine
            .eval_script("function F(v) { this.v = v } new F(7).v")
            .expect("construct"),
        "7"
    );
    assert_eq!(
        engine
            .eval_script(
                "var getter = function () { return 5 }; var o = {}; \
                 Object.defineProperty(o, 'x', { get: getter }); o.x"
            )
            .expect("getter"),
        "5"
    );
    assert_eq!(
        engine
            .eval_script(
                "var primitive = function (hint) { return hint === 'number' ? 3 : 's' }; \
                 var o = { [Symbol.toPrimitive]: primitive }; o * 2"
            )
            .expect("toPrimitive"),
        "6"
    );
    engine
        .eval_script(
            "var out = 0; var cb = function (v) { return v + 1 }; \
             Promise.resolve(1).then(cb).then(function (v) { out = v }); 0",
        )
        .expect("promise");
    assert_eq!(engine.eval_script("out").expect("settled"), "2");
}
fn padding() -> String {
    "var padding = 1; ".repeat(40)
}
#[test]
fn indirect_eval_lazy_function_captures_eval_scope() {
    let pad = padding();
    let source = format!("(0, eval)(\"let a = 4; (function () {{ {pad} return a; }})\")()");
    let mut engine = Engine::new().expect("engine");
    assert_eq!(engine.eval_script(&source).expect("indirect eval"), "4");
}
#[test]
fn lazy_function_caller_matches_sloppy_and_strict_rules() {
    let pad = padding();
    let sloppy = format!("function f() {{ {pad} }} f.caller === null");
    let strict = format!(
        "\"use strict\"; function f() {{ {pad} }} try {{ f.caller; 'ok' }} catch (e) {{ e.name }}"
    );
    let mut engine = Engine::new().expect("engine");
    assert_eq!(engine.eval_script(&sloppy).expect("sloppy caller"), "true");
    assert_eq!(
        engine.eval_script(&strict).expect("strict caller"),
        "TypeError"
    );
}
#[test]
fn lazy_function_with_three_hundred_locals_sums() {
    let mut decls = String::new();
    let mut sum = String::new();
    for value in 0..300 {
        decls.push_str(&format!("let v{value} = {value}; "));
        if value > 0 {
            sum.push_str(" + ");
        }
        sum.push_str(&format!("v{value}"));
    }
    let source = format!("function f() {{ {decls} return {sum}; }} f()");
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine.eval_script(&source).expect("spilled lazy function"),
        "44850"
    );
}
#[test]
fn immediate_call_arguments_and_single_function_scripts_compile_at_once() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(0);
    assert_eq!(
        engine
            .eval_script(
                "(function (root, factory) { return factory(4) })(this, function (v) { return v + 3 })"
            )
            .expect("umd"),
        "7"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(cfg!(feature = "preparse_all") || (created, compiled) == (0, 0));
    let mut realm = Realm::new().expect("realm");
    realm.vm.enable_lazy_compilation(0);
    let value = realm
        .vm
        .eval_source("(function (a, b) { return a + b })", &mut DefaultHost)
        .expect("single function");
    let object = value.as_object().expect("closure");
    let out = realm
        .vm
        .call_value(
            Value::from_object(object),
            Value::UNDEFINED,
            &[Value::from_i32(1), Value::from_i32(2)],
            &mut DefaultHost,
        )
        .expect("call");
    assert_eq!(out.as_i32(), Some(3));
    let (created, compiled, _) = realm.vm.lazy_run_stats();
    assert_eq!((created, compiled), (0, 0));
}
#[test]
fn functions_in_array_named_and_constructed_arguments_stay_deferred() {
    for source in [
        "(function (f) { return f })([function () { return 1 }])",
        "Boolean(function () { return 1 })",
        "new Boolean(function () { return 1 })",
    ] {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation(0);
        engine.eval_script(source).expect("eval");
        let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
        assert_eq!(created, 1, "source {source}");
        assert_eq!(compiled, 0, "source {source}");
    }
}
#[test]
fn immediate_marked_functions_keep_metadata() {
    let cases = [
        "(function (root, factory) { return [factory.name, factory.length, String(factory)].join('|') })(this, function named(a, b) { return a + b })",
        "(function named(a, b) { return a + b })",
    ];
    for source in cases {
        let mut eager = Engine::new().expect("eager");
        let expected = eager.eval_script(source).expect("eager eval");
        let mut lazy = Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation(0);
        let actual = lazy.eval_script(source).expect("lazy eval");
        assert_eq!(actual, expected, "source {source}");
    }
}
#[test]
fn a_function_inside_a_late_one_has_its_own_text() {
    let source = "/* first */ function outer() { function inner() { return () => 1 } return inner }
        const inner = outer(); [String(inner), String(inner())].join('|')";
    let text = lazy_engine().eval_script(source);
    let expected = "function inner() { return () => 1 }|() => 1";
    assert_eq!(text.as_deref(), Ok(expected));
}
#[test]
fn first_calls_keep_all_arguments_and_clear_the_missing_ones() {
    check(
        &[],
        &[
            (
                "function f(a, ...rest) { var u; return [a, u, ...rest].map(String).join() }
                 f(1, 2, 3, 4, 5, 6, 7, 8, 9)",
                "1,undefined,2,3,4,5,6,7,8,9",
            ),
            (
                "function f() { let own = 'x'; return [...arguments, own].join('') }
                 f(1, 2, 3, 4, 5, 6, 7, 8, 9)",
                "123456789x",
            ),
            (
                "function fill(a, b, c, d, e, f, g, h) { return a + h }
                 function f(a, b, c, d, e) { let u; return [a, b, c, d, e, u].map(String).join() }
                 fill(1, 2, 3, 4, 5, 6, 7, 8) + f(1)",
                "91,undefined,undefined,undefined,undefined,undefined",
            ),
            (
                "function f(...a) { return a.length + a[299] } f(...Array(300).fill(7))",
                "307",
            ),
            (
                "function g() { return 5 }
                 function f(a = g(), b = a + 1, ...rest) { return [a, b, ...rest].join() }
                 f(undefined, undefined, 3, 4, 5, 6, 7, 8, 9)",
                "5,6,3,4,5,6,7,8,9",
            ),
        ],
    );
}
#[test]
fn functions_compile_whichever_way_they_are_first_called() {
    const BASE: &str = "function P(...a) { this.a = a.join(''); this.t = new.target } ";
    let with_base = |rest: &str| format!("{BASE}{rest}");
    check(
        &[],
        &[
            (
                "function P(a, b) { var u; this.s = [a, b, u, arguments.length, new.target === P].map(String).join() }
                 new P(1).s",
                "1,undefined,undefined,1,true",
            ),
            (
                &with_base(
                    "class B extends P { constructor(a, b) { super(a, b, 3, 4, 5, 6) } }
                     const b = new B(1, 2); b.a + (b.t === B)",
                ),
                "123456true",
            ),
            (
                &with_base(
                    "class B extends P { f = 7 } const b = new B(1, 2, 3, 4, 5, 6, 7, 8, 9);
                     b.a + b.f + (b.t === B)",
                ),
                "1234567897true",
            ),
            (
                &with_base(
                    "class B extends P { constructor(...a) { super(...a, 'z') } }
                     new B(1, 2, 3, 4, 5, 6, 7, 8, 9).a",
                ),
                "123456789z",
            ),
            (
                &with_base("Reflect.construct(P, [1, 2, 3], Array).t === Array"),
                "true",
            ),
            (
                "function inner(a, b) { return [a, b, ...arguments].join() }
                 function outer() { return inner.apply(this, arguments) }
                 outer(1, 2, 3, 4) + ';' + outer(1, 2, 3, 4, 5, 6, 7, 8, 9)",
                "1,2,1,2,3,4;1,2,1,2,3,4,5,6,7,8,9",
            ),
            (
                "function f(a) { 'use strict'; return typeof this + a + arguments.length }
                 f.apply('s', [1, 2, 3])",
                "string13",
            ),
            (
                "function f(a) { 'use strict'; return typeof this + a + arguments.length }
                 f.bind('s', 1)(2, 3)",
                "string13",
            ),
            (
                "function f(a) { return typeof this + a + arguments.length } f.call('s', 1, 2)",
                "object12",
            ),
            (
                "function f() { return this === globalThis } function g() { 'use strict'; return this }
                 [f(), String(g())].join()",
                "true,undefined",
            ),
            (
                "[1, 2, 3].map(function (v, i, all) { var u; return v + i + all.length + String(u) }).join()",
                "4undefined,6undefined,8undefined",
            ),
            (
                "'abc'.replace(/b/, function (m, at, all) { return m + at + all + arguments.length })",
                "ab1abc3c",
            ),
            (
                "[3, 1, 2].sort(function (a, b) { let d = a - b; return d }).join('')",
                "123",
            ),
            (
                "new Proxy(function (a) { return a + arguments.length }, {})(1, 2)",
                "3",
            ),
        ],
    );
}
/// The caches of these reads, writes and calls are filled by the first function. The next ones
/// then have their first call in the fast path, which has looked at nothing but the stub.
#[test]
fn accessors_and_methods_may_be_new_to_a_filled_cache() {
    check(
        &[],
        &[
            (
                "const p = {}, o = Object.create(p), seen = [];
                 for (const get of [function () { return this === o && 'a' },
                     function () { var u; return 'b' + u }, function () { let n = 1, m = 2; return n + m }]) {
                     Object.defineProperty(p, 'x', { configurable: true, get });
                     for (let i = 0; i < 3; i++) seen.push(o.x);
                 }
                 seen.join()",
                "a,a,a,bundefined,bundefined,bundefined,3,3,3",
            ),
            (
                "const p = {}, o = Object.create(p), seen = [];
                 for (const set of [function (v) { let w; this.s = [v, w].map(String).join() },
                     function (v, extra) { this.s = v + String(extra) }]) {
                     Object.defineProperty(p, 'x', { configurable: true, set });
                     for (let i = 0; i < 3; i++) { const kept = [i, o.x = i, i]; seen.push(o.s + kept.join('')) }
                 }
                 seen.join('|')",
                "0,undefined000|1,undefined111|2,undefined222|0undefined000|1undefined111|2undefined222",
            ),
            (
                "const o = {}, seen = [];
                 for (const m of [function () { return 1 }, function (a, b) { let c = 3; return c + String(b) }, () => 5]) {
                     o.m = m; for (let i = 0; i < 3; i++) seen.push(o.m(i));
                 }
                 seen.join()",
                "1,1,1,3undefined,3undefined,3undefined,5,5,5",
            ),
        ],
    );
}
#[test]
fn first_calls_may_recurse_and_throw() {
    check(
        &[],
        &[
            (
                "function f(n) { let own = n; return n ? f(n - 1) + own : 0 } f(50)",
                "1275",
            ),
            (
                "function even(n) { return n === 0 || odd(n - 1) }
                 function odd(n) { return n !== 0 && even(n - 1) } even(301)",
                "false",
            ),
            (
                "function walk(n) { const sub = function (k) { return k + n }; return n ? sub(n) + walk(n - 1) : 0 }
                 walk(10)",
                "110",
            ),
            (
                "var seen = [];
                 function f(n) { try { if (n) f(n - 1); else throw 'deep' } catch (e) { return e + n } finally { seen.push(n) } return n }
                 [f(2), ...seen].join()",
                "2,0,1,2",
            ),
            (
                "const names = [];
                 for (const run of [() => (function () { throw 'call' })(), () => new (function () { throw 'new' }),
                     () => [1].map(function () { throw 'map' }), () => (function () { throw 'apply' }).apply(null, [1, 2])])
                     try { run() } catch (e) { names.push(e) }
                 names.join()",
                "call,new,map,apply",
            ),
        ],
    );
}
#[test]
fn closures_made_from_a_stub_run_the_compiled_function() {
    check(
        &[],
        &[
            (
                "function make(n) { const own = { n }; return function (d) { var u; own.n += d; return own.n + String(u) } }
                 const a = make(1), b = make(10), c = make(100); [b(1), a(1), c(1), b(1)].join()",
                "11undefined,2undefined,101undefined,12undefined",
            ),
            (
                "function make() { return function inner(a, b = 1) { this.v = a } }
                 const a = make(), b = make(), proto = b.prototype; a.call({}, 1); const x = new b(4);
                 [x.v, Object.getPrototypeOf(x) === proto, x instanceof b, x instanceof a, b.length, b.name].join()",
                "4,true,true,false,1,inner",
            ),
        ],
    );
}
#[test]
fn callers_with_many_locals_can_make_the_first_call() {
    let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
    let source = format!(
        "function id(a, b, ...rest) {{ let c; return [a.v, b.v, rest.length, c].map(String).join('') }}
         function P(a) {{ let c = a.v; this.p = c }}
         function last(a) {{ return a.v }}
         function wide() {{ let {}; return [id({{ v: 1 }}, {{ v: 2 }}, 3, 4, 5), new P({{ v: v298 }}).p,
             last.apply(null, [{{ v: 3 }}, 4]), [{{ v: 5 }}].map(last), v299].join() }}
         wide() + ';' + wide()",
        list.join(", ")
    );
    let once = "123undefined,298,3,5,299";
    check(&[], &[(&source, &format!("{once};{once}"))]);
}
fn collect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    for size in [SlabClass::Class0, SlabClass::Class1, SlabClass::Class2].repeat(60) {
        vm.alloc_plain_object(size, ShapeId::EMPTY);
    }
    Ok(Value::UNDEFINED)
}
/// The stub has two registers. If the frame still ended there, a collection would free what the
/// others refer to.
#[test]
fn a_collection_in_the_first_call_sees_all_registers() {
    check(
        &[("collect", collect)],
        &[
            (
                "function f(a) { const own = { v: 5 }, other = { v: 6 }; collect(); return a.v + own.v + other.v }
                 f({ v: 1 })",
                "12",
            ),
            (
                "function g(...a) { return a.map((o) => o.v).join('') }
                 function f() { collect(); return g.apply(this, arguments) }
                 f({ v: 1 }, { v: 2 }, { v: 3 }, { v: 4 }, { v: 5 })",
                "12345",
            ),
            (
                "function f(a, b) { const sum = () => a.v + b.v; collect(); return sum() }
                 [[{ v: 1 }, { v: 2 }]].map((pair) => f(...pair)).join()",
                "3",
            ),
        ],
    );
}
/// Describes the frame of the function that calls it.
fn frame_shape(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let frame = vm.frames.last().expect("caller");
    let parts = [
        frame.reg_end() - frame.reg_base(),
        u32::from(frame.argc()),
        u32::from(frame.flags()),
        frame.upvals_len(),
    ];
    let shape = parts
        .iter()
        .fold(0.0, |all, &part| all * 1024.0 + f64::from(part));
    Ok(Value::from_f64(shape))
}
#[test]
fn the_first_call_gets_the_same_frame_as_the_next() {
    check(
        &[("shape", frame_shape)],
        &[(
            "const shapes = []; let captured = 1;
             const all = [
                 [function (a, b) { let x = a, y = b; return shape() }, []],
                 [function (a, b) { let x = a, y = b, z = [x, y]; return shape() }, [1]],
                 [function (a, b) { let x = a, y = b; return shape() }, Array(40).fill(1)],
                 [function (a) { 'use strict'; return shape() }, [1, 2]],
                 [function () { captured++; return shape() }, []],
                 [(a, ...rest) => shape(), [1, 2, 3]],
             ];
             for (const [f, args] of all) shapes.push(f(...args) === f(...args));
             function F(a) { let x = a; this.s = shape() } shapes.push(new F(1).s === new F(1).s);
             shapes.join()",
            "true,true,true,true,true,true,true",
        )],
    );
}
/// A call decides from the stub how to enter the function, so the two must agree on all but
/// the number of registers.
#[test]
fn a_stub_promises_what_the_function_keeps() {
    for function in [
        "function () { return 1 }",
        "function (a, b = 1, ...c) { return arguments.length }",
        "function (a) { 'use strict'; return this }",
        "function ({ a, b }, [c]) { with_ = a; return new.target }",
        "() => 1",
        "(a, b) => { 'use strict'; return a }",
        "function () { return outer++ }",
        "() => outer + this.x",
    ] {
        let mut engine = lazy_engine();
        let setup = format!("var with_, f; (() => {{ let outer = 1; f = {function} }})(); 0");
        engine.eval_script(&setup).expect("setup");
        let chunk_id = stub_chunk(&engine.realm().vm);
        let vm = &mut engine.realm_mut().vm;
        let chunk = vm.chunks.get_mut(chunk_id).expect("chunk");
        assert!(matches!(chunk.storage, ChunkStorage::Lazy(_)), "{function}");
        assert!(chunk.enter(Entry::RUNS).is_none(), "{function}");
        let ChunkStorage::Lazy(lazy_id) = chunk.storage else {
            unreachable!();
        };
        let lazy = vm.lazy_store.entry(lazy_id).expect("lazy");
        let plan_len = vm.lazy_store.plan_len_of(lazy_id, lazy) as usize;
        let before = (
            vm.chunk_flags(chunk_id),
            vm.chunk_length(chunk_id),
            vm.chunk_property_name(chunk_id),
            plan_len,
        );
        engine.eval_script("f({}, []); 0").expect(function);
        let vm = &mut engine.realm_mut().vm;
        let chunk = vm.chunks.get_mut(chunk_id).expect("chunk");
        let (entry, body) = chunk.enter(Entry::RUNS).expect("code");
        let keeps = entry.has(Entry::RUNS) && entry.has(Entry::CALLS);
        assert!(keeps, "{function}");
        assert_eq!(
            (before.0.expect("flags").0, before.1, before.2, before.3),
            (
                body.flags.0 & (ChunkFlags::STRICT | ChunkFlags::ARROW | ChunkFlags::METHOD),
                body.length,
                body.property_name(),
                body.upvalues.len()
            ),
            "{function}"
        );
    }
}
#[test]
fn a_failed_first_call_leaves_nothing_behind_and_can_be_repeated() {
    let mut engine = lazy_engine();
    let setup = "var holder; function make() { let secret = 41;
             holder = function (a, b) { return [secret, this === globalThis, arguments.length].join() } }
         make(); 0";
    engine.eval_script(setup).expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let id = capturing_entry(vm) as usize;
    let saved = vm
        .lazy_store
        .plan_len_of(id as u32, &vm.lazy_store.entries[id]);
    vm.lazy_store.set_plan_len(id as u32, 0);
    let compiled = vm.lazy_run_stats().1;
    for call in [
        "holder(1, 2, 3)",
        "new holder(1)",
        "new (class extends holder {})(1, 2, 3)",
        "Reflect.construct(holder, [1], Array)",
        "holder.call({}, 1)",
        "holder.apply(null, [1, 2, 3])",
        "holder.bind(null, 1)(2)",
        "[1, 2].map(holder)",
        "Object.defineProperty({}, 'x', { get: holder }).x",
    ] {
        let source = format!("try {{ {call}; 'none' }} catch (e) {{ e.message }}");
        let message = engine.eval_script(&source).expect(call);
        assert_eq!(message, "lazy upvalue plan missed capture", "{call}");
        let vm = &engine.realm().vm;
        assert!(vm.frames.is_empty() && vm.cold_frames.is_empty(), "{call}");
        assert_eq!(vm.native_depth, 0, "{call}");
    }
    let vm = &mut engine.realm_mut().vm;
    assert_eq!(vm.lazy_run_stats().1, compiled);
    vm.lazy_store.set_plan_len(id as u32, saved);
    let first = engine.eval_script("holder(1, 2, 3)").expect("compiles");
    assert_eq!(first, "41,true,3");
}
