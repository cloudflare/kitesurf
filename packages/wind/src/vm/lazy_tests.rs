// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! VM first-call compilation, lifetime rules, and hookup tests.

use std::cell::RefCell;

use super::*;
use crate::compiler::bytecode::{Opcode, decode_op};
use crate::compiler::lazy_store::LazyPlan;
use crate::compiler::{evict_chunk, restore_chunk};
use crate::error::ErrorKind;
use crate::host::CodeStore as SwapStore;
use crate::realm::Realm;
use crate::value::{ChunkId, Value};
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
            .and_then(|chunk| chunk.as_resident())
            .is_some_and(|body| {
                body.code
                    .first()
                    .is_some_and(|word| decode_op(*word) == Opcode::CompileLazy)
            })
        {
            return id;
        }
    }
    panic!("missing lazy stub chunk");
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
    let vm = &mut engine.realm_mut().vm;
    let entry_id = vm
        .lazy_store
        .entries
        .iter()
        .enumerate()
        .find_map(|(index, slot)| {
            let entry = slot.as_ref()?;
            (!entry.plan.pairs.is_empty()).then_some(index as u32)
        })
        .expect("holder entry");
    let script = vm.lazy_store.entries[entry_id as usize]
        .as_ref()
        .expect("entry")
        .script;
    vm.lazy_store.entries[entry_id as usize]
        .as_mut()
        .expect("entry")
        .plan = LazyPlan::default();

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
    assert!(!evict_chunk(&mut vm.chunks, stub, &store).expect("stub evict"));
    assert_eq!(engine.eval_script("f()").expect("call"), "7");
    let vm = &mut engine.realm_mut().vm;
    assert!(evict_chunk(&mut vm.chunks, stub, &store).expect("compiled evict"));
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
    assert_eq!((created, compiled), (0, 0));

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
