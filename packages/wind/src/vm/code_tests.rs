// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Code that nothing can run any more is freed, and all other code still works. Most tests let
//! new code take the freed numbers, because a forgotten reference would then run that instead.

use alloc::format;
use alloc::string::String;

use crate::error::JsError;
use crate::gc::GcStats;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

const ZEAL: bool = cfg!(feature = "gc_zeal");

/// Compiles more functions than any of the tests frees, so that these get all the numbers. A
/// call through a number that was forgotten then returns `undefined`.
const CHURN: &str = "function churn() { for (let i = 0; i < 12; i++) \
    new Function('const f = () => {}; const g = () => {}; f(); g()')() }";

fn collect_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn engine() -> Engine {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("collect");
    let value = vm.register_native(atom, collect_native);
    vm.declare_global(atom, value, true);
    run(&mut engine, CHURN);
    engine
}

fn run(engine: &mut Engine, source: &str) -> String {
    let result = engine.eval_script(source);
    result.unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn collect(engine: &mut Engine) -> GcStats {
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost)
}

fn chunks(engine: &Engine) -> usize {
    engine.realm().vm.chunks.used_len()
}

fn code_bytes(engine: &Engine) -> usize {
    engine.realm().vm.chunks.page_bytes()
}

fn collect_young(engine: &mut Engine) -> GcStats {
    let vm = &mut engine.realm_mut().vm;
    vm.collect_young(&mut DefaultHost)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Collections {
    None,
    Full,
    /// A full one frees the numbers, and the young ones must not touch what takes them next.
    Mixed,
}

/// Runs `setup` once and then each script, with and without collections before every step.
/// The scripts go on from where the one before them stopped.
fn outlives(setup: &str, steps: &[(&str, &str)]) {
    for mode in [Collections::None, Collections::Full, Collections::Mixed] {
        let mut engine = engine();
        run(&mut engine, setup);
        for (source, expected) in steps {
            if mode != Collections::None {
                collect(&mut engine);
                run(&mut engine, "churn()");
            }
            match mode {
                Collections::None => {}
                Collections::Full => drop(collect(&mut engine)),
                Collections::Mixed => assert_eq!(collect_young(&mut engine).chunks_freed, 0),
            }
            let result = run(&mut engine, source);
            assert_eq!(&result, expected, "{setup} then {source}, {mode:?}");
        }
    }
}

#[test]
fn shared_eval_text_is_counted_once_and_survives_gc() {
    let mut engine = engine();
    run(
        &mut engine,
        "var src = ['(function () { /* ', 'a'.repeat(60000), ' */ return 7; })'].join(''); 0",
    );
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    let code_before = code_bytes(&engine);
    assert_eq!(
        run(
            &mut engine,
            "var fnA = eval(src), fnB = (0, eval)(src); fnA() + fnB()"
        ),
        "14"
    );
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    assert!(code_bytes(&engine) < code_before + 16_384);
    assert_eq!(
        run(
            &mut engine,
            "fnA.toString() === src.slice(1, -1) && fnB.toString() === src.slice(1, -1)"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "var j = ['[\"', 'z'.repeat(200), '\"]'].join(''); eval(j); JSON.parse(j)[0].length"
        ),
        "200"
    );
    run(
        &mut engine,
        &format!(
            "var keptScript = () => {{ /* {} */ return 9; }}; 0",
            "b".repeat(40_000)
        ),
    );
    let with_kept = code_bytes(&engine);
    assert!(with_kept >= 40_000);
    run(&mut engine, "src = null; fnB = null; 0");
    collect(&mut engine);
    assert_eq!(
        run(&mut engine, "fnA() + ',' + fnA.toString().length"),
        "7,60032"
    );
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    run(&mut engine, "fnA = null; 0");
    collect(&mut engine);
    assert!(code_bytes(&engine) >= 40_000);
    assert_eq!(run(&mut engine, "keptScript()"), "9");
    run(&mut engine, "keptScript = null; 0");
    collect(&mut engine);
    assert!(code_bytes(&engine) < with_kept - 35_000);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

/// The string that a function was made from can die first. Its text then counts as code until the
/// function is gone too. A young collection finds that out only while the string is young.
#[test]
fn a_text_that_outlives_its_string_counts_as_code() {
    for young in [false, true] {
        if young && ZEAL {
            continue;
        }
        let mut engine = engine();
        collect(&mut engine);
        run(
            &mut engine,
            "var src = ['(function () { /* ', 'a'.repeat(60000), ' */ return 7 })'].join(''); \
             var f = eval(src); 0",
        );
        let shared = code_bytes(&engine);
        run(&mut engine, "src = null; 0");
        if young {
            assert!(!collect_young(&mut engine).full);
        } else {
            collect(&mut engine);
        }
        let alone = code_bytes(&engine);
        assert!(
            alone > shared + 50_000,
            "{shared} to {alone}, young: {young}"
        );
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        collect(&mut engine);
        assert_eq!(run(&mut engine, "f() + f.toString().length"), "60038");
        assert!(code_bytes(&engine) > shared + 50_000, "young: {young}");
        run(&mut engine, "f = null; 0");
        collect(&mut engine);
        let left = code_bytes(&engine);
        assert!(left + 50_000 < alone, "{alone} to {left}, young: {young}");
        assert!(engine.realm().vm.heap.miscounted().is_empty());
    }
}

#[test]
fn code_that_ran_once_leaves_nothing_behind() {
    for (body, count) in [
        ("eval('var a = ' + i + '; a + 1')", 10_000),
        ("new Function('x', 'return x + ' + i)(1)", 10_000),
        ("(0, eval)('(function () { return ' + i + ' })()')", 500),
        (
            "(() => { let own = i; return eval('own + (() => own)()') })()",
            500,
        ),
        ("eval('(class { p = ' + i + '; m() { return 1 } })')", 500),
        (
            "[...eval('(function* (a = 1) { yield a; yield 2 })')()]",
            500,
        ),
        ("eval('(async function (a) { await a; return a })')(i)", 500),
        ("try { eval('throw ' + i) } catch (e) { e }", 500),
        ("eval('(s => s)`a${' + i + '}b`').raw[0]", 500),
    ] {
        let mut engine = engine();
        let spin = format!("function spin(n) {{ for (let i = 0; i < n; i++) {body} }} spin(5); 0");
        run(&mut engine, &spin);
        collect(&mut engine);
        let before = (chunks(&engine), code_bytes(&engine));
        let count = if ZEAL { 20 } else { count };
        run(&mut engine, &format!("spin({count}); 0"));
        collect(&mut engine);
        assert_eq!(chunks(&engine), before.0, "{body}");
        // The caches of the loop itself may still have grown a little since the first rounds.
        // One round more or less would not be noticed, but a leak in every round is.
        let after = code_bytes(&engine);
        assert!(after < before.1 + 4096, "{body}: {} to {after}", before.1);
    }
}

/// Most pages never ask for a collection. The code has to count towards the next one, or it
/// would fill the memory while the objects of the page still fit in.
#[test]
fn new_code_makes_a_collection_due() {
    let text = "x".repeat(8000);
    let mut engine = engine();
    collect(&mut engine);
    let before = chunks(&engine);
    let count = if ZEAL { 20 } else { 3000 };
    let source = format!("(function () {{ return '{text}' }})().length");
    for _ in 0..count {
        assert_eq!(run(&mut engine, &source), "8000");
    }
    assert!(chunks(&engine) < before + count, "scripts without a loop");
    let spin = format!("for (let i = 0; i < {count}; i++) new Function(\"return '{text}'\")(); 0");
    run(&mut engine, &spin);
    assert!(chunks(&engine) < before + count, "a loop");
}

#[test]
fn code_counts_as_memory_that_is_not_garbage() {
    let mut engine = engine();
    collect(&mut engine);
    let heap = |engine: &Engine| {
        let heap = &engine.realm().vm.heap;
        assert!(heap.miscounted().is_empty());
        (heap.live_bytes(), heap.gc_threshold())
    };
    let before = heap(&engine);
    let functions: String = (0..200)
        .map(|n| format!("function f{n}(a) {{ return a + {n} }} "))
        .collect();
    run(
        &mut engine,
        &format!("var kept = () => {{ {functions} }}; kept(); 0"),
    );
    const MIN_CODE: usize = 200 * 70;
    let added = code_bytes(&engine);
    assert!(added > MIN_CODE, "{added}");
    assert!(heap(&engine).0 > before.0 + MIN_CODE);
    // The threshold moves along with the code that stays. The room for garbage is a share of
    // the objects alone.
    collect(&mut engine);
    let after = heap(&engine);
    let room = |(live, threshold): (usize, usize)| threshold - live;
    assert!(after.1 > before.1 + MIN_CODE);
    assert!(room(after) < room(before) + 16 * 1024);
    run(&mut engine, "kept = null; 0");
    collect(&mut engine);
    assert!(heap(&engine).0 < after.0 - MIN_CODE);
}

#[test]
fn constants_of_dead_code_go_in_the_same_collection() {
    let mut engine = engine();
    collect(&mut engine);
    let strings = |engine: &Engine| engine.realm().vm.heap.strings.live_bytes();
    let before = strings(&engine);
    let source = "eval('\"' + 'ab'.repeat(200000) + '\".length')";
    assert_eq!(run(&mut engine, source), "400000");
    collect(&mut engine);
    let after = strings(&engine);
    assert!(after < before + 10_000, "{before} to {after}");
}

#[test]
fn functions_outlive_the_script_that_created_them() {
    outlives(
        "var f = eval('(function () { return 7 })'); 0",
        &[("f()", "7"), ("f()", "7")],
    );
    outlives(
        "var f = new Function('return () => () => 3')(); 0",
        &[("f()()", "3"), ("f = f(); f()", "3"), ("f()", "3")],
    );
    outlives(
        "var f = new Function('a', 'b', 'return a + b').bind(null, 1); 0",
        &[("f(2)", "3"), ("[1, 2].map(f).join()", "2,3")],
    );
    outlives(
        "var f = eval('(function () { let own = 2; return () => eval(\"own + 1\") })()'); 0",
        &[("f()", "3"), ("f()", "3")],
    );
    outlives(
        "var f = eval('(function fact(n) { return n < 2 ? 1 : n * fact(n - 1) })'); 0",
        &[("f(5)", "120"), ("f(6)", "720")],
    );
    outlives(
        "var o = eval('({ get x() { return this.v }, set x(v) { this.v = v * 2 }, \
             [Symbol.toPrimitive]() { return 9 } })'); 0",
        &[("o.x = 4; o.x", "8"), ("o + 1", "10")],
    );
}

#[test]
fn classes_keep_their_constructors_fields_and_methods() {
    outlives(
        "var A = eval('(class { x = 5; #p = (() => 2)(); static s = 3; constructor() { this.y = 1 } \
             get sum() { return this.x + this.#p + this.y + A.s } })'); \
         var B = eval('(class extends A { z = 10; get sum() { return super.sum + this.z } })'); 0",
        &[
            ("new A().sum", "11"),
            ("new B().sum", "21"),
            ("new B().sum", "21"),
        ],
    );
}

#[test]
fn suspended_functions_go_on_when_nothing_else_has_their_code() {
    outlives(
        "var g = eval('(function* (a = 1) { yield a; const f = () => a + 1; yield f(); return a })()'); 0",
        &[
            ("g.next().value", "1"),
            ("g.next().value", "2"),
            ("g.next().value", "1"),
        ],
    );
    outlives(
        "var make = eval('(function* (a = 4, b = () => a) { yield b() })'); 0",
        &[
            ("make().next().value", "4"),
            ("make(5).next().value", "5"),
            ("make().next().value", "4"),
        ],
    );
    outlives(
        "var log = [], go; eval('(async function (v) { log.push(v); v += await new Promise(r => go = r); \
             log.push(v); await null; log.push((() => v + 1)()) })(1)'); 0",
        &[
            ("log.join()", "1"),
            ("go(2); 0", "0"),
            ("log.join()", "1,3,4"),
        ],
    );
    outlives(
        "var log = [], g = eval('(async function* () { yield 1; yield (() => 2)() })()'); 0",
        &[
            ("g.next().then(r => log.push(r.value)); 0", "0"),
            ("g.next().then(r => log.push(r.value)); 0", "0"),
            ("log.join()", "1,2"),
        ],
    );
}

#[test]
fn objects_that_call_back_later_keep_the_code() {
    outlives(
        "var go, seen; eval('new Promise(r => go = r).then(function (v) { seen = v * 2 })'); 0",
        &[("go(4); 0", "0"), ("seen", "8")],
    );
    outlives(
        "var it = Iterator.from([1, 2]).map(eval('(x => x * 3)')); 0",
        &[("it.next().value", "3"), ("it.next().value", "6")],
    );
    outlives(
        "var p = new Proxy({}, eval('({ get(t, k) { return k + 1 } })')); 0",
        &[("p.a", "a1"), ("p.b", "b1")],
    );
    outlives(
        "var key = {}, weak = new WeakMap; weak.set(key, eval('(() => 6)')); 0",
        &[("weak.get(key)()", "6"), ("weak.get(key)()", "6")],
    );
}

/// The strings of a tagged template are an object that only the code refers to. Here it is a key
/// in a weak map, so code, objects and weak maps all have to be marked together.
#[test]
fn template_objects_live_as_long_as_their_code() {
    outlives(
        "var t = eval('(() => (s => s)`a${1}b`)'), first = t(); 0",
        &[("t() === first", "true"), ("t().raw.join()", "a,b")],
    );
    outlives(
        "var t = eval('(() => (s => s)`key`)'), weak = new WeakMap; \
         weak.set(t(), eval('(() => 9)')); 0",
        &[("weak.get(t())()", "9"), ("weak.get(t())()", "9")],
    );
}

#[test]
fn the_text_of_a_function_outlives_its_script() {
    let named = "function named(a) { return a }";
    outlives(
        &format!("var f = eval('({named})'), g = new Function('b', 'return b'); 0"),
        &[
            ("String(f)", named),
            ("String(g)", "function anonymous(b\n) {\nreturn b\n}"),
        ],
    );
}

/// Collects in the middle of functions that no variable refers to any more. The numbers that are
/// free by then go to other code at once.
#[test]
fn running_code_is_never_freed() {
    for (source, expected) in [
        (
            "eval('collect(); churn(); const f = () => 5; collect(); churn(); f()')",
            "5",
        ),
        (
            "(0, eval)('collect(); churn(); [1, 2].map((v) => v + 1).join()')",
            "2,3",
        ),
        (
            "var once = new Function('n', 'once = null; collect(); churn(); return [n].map((v) => v + 1)[0]'); once(1)",
            "2",
        ),
        (
            "eval('(function down(n) { collect(); churn(); return n ? 1 + down(n - 1) : 0 })')(3)",
            "3",
        ),
        (
            "[...eval('(function* () { for (let i = 0; i < 3; i++) { collect(); churn(); yield i } })()')].join()",
            "0,1,2",
        ),
        (
            "eval('(function* (a = (collect(), churn(), 8)) { yield a })')().next().value",
            "8",
        ),
        (
            "eval('({ get x() { collect(); churn(); return 4 } })').x",
            "4",
        ),
        (
            "new (eval('(class { y = (collect(), churn(), 1); constructor() { collect(); churn(); this.z = this.y + 1 } })'))().z",
            "2",
        ),
        (
            "[3, 1, 2].sort(eval('((a, b) => { collect(); churn(); return a - b })')).join()",
            "1,2,3",
        ),
        (
            "try { eval('try { collect(); churn(); throw new RangeError } finally { collect(); churn() }') } catch (e) { e.name }",
            "RangeError",
        ),
    ] {
        let mut engine = engine();
        assert_eq!(run(&mut engine, source), expected, "{source}");
        assert_eq!(run(&mut engine, source), expected, "{source} again");
    }
}

/// The trace is only rendered when it is read. By then the functions are gone, and their
/// numbers must not have been used again.
#[test]
fn a_stack_trace_still_names_freed_code() {
    let mut engine = engine();
    collect(&mut engine);
    let before = chunks(&engine);
    let script = "function outer() { return new Function('return function gone() { return new Error(\"m\") }')()() } \
        var saved = outer(); outer = null; 0";
    let vm = &mut engine.realm_mut().vm;
    vm.eval_source_named(&mut DefaultHost, script, Some("https://example.test/a.js"))
        .expect("setup");
    let bytes = code_bytes(&engine);
    collect(&mut engine);
    assert!(code_bytes(&engine) < bytes);
    run(&mut engine, "churn()");
    engine.realm_mut().vm.reclaim_atoms(0);
    collect(&mut engine);
    assert_eq!(chunks(&engine), before + 3);
    let url = "https://example.test/a.js";
    assert_eq!(
        run(&mut engine, "saved.stack"),
        format!(
            "Error: m\n    at gone (<anonymous>:3:33)\n    at outer ({url}:1:27)\n    at {url}:1:110"
        )
    );
    collect(&mut engine);
    assert_eq!(chunks(&engine), before);
}

#[test]
fn late_functions_compile_after_their_siblings_were_freed() {
    let mut engine = engine();
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    collect(&mut engine);
    let before = chunks(&engine);
    let entries = |engine: &Engine| engine.realm().vm.lazy_mem_stats().live_entries;
    let texts = |engine: &Engine| engine.realm().vm.lazy_mem_stats().script_bytes;
    let idle = (entries(&engine), texts(&engine));
    let setup = "var keep = (() => { const k = 40; const a = function () { return 'a' }, \
        b = function (n) { return function () { return k + n } }; \
        const c = function () { return b(2)() }; return c })(); 0";
    run(&mut engine, setup);
    let created = entries(&engine);
    collect(&mut engine);
    assert_eq!(entries(&engine), created - 1, "`a` can never be called");
    // This takes over the entry of `a`. If the store mixed them up, one of them would run the
    // code of the other.
    run(&mut engine, "var other = function () { return 'other' }; 0");
    collect(&mut engine);
    assert_eq!(run(&mut engine, "keep()"), "42");
    collect(&mut engine);
    assert_eq!(run(&mut engine, "keep() + other()"), "42other");
    run(&mut engine, "keep = other = null; 0");
    collect(&mut engine);
    assert_eq!((entries(&engine), texts(&engine)), idle);
    assert_eq!(chunks(&engine), before);
}

/// A function of an indirect eval stays in the lazy store after the script around it is freed.
/// Collections free its chunk and give its number to other code, and its first call must still
/// compile and run it.
#[test]
fn functions_of_an_eval_run_after_a_collection() {
    let mut engine = engine();
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    collect(&mut engine);
    let idle = {
        let stats = engine.realm().vm.lazy_mem_stats();
        (stats.live_entries, stats.script_bytes)
    };
    let pad = "/* pad */ ".repeat(600);
    let source = format!("var f = (0, eval)('(function () {{ {pad} return 42 }})'); 0");
    run(&mut engine, &source);
    assert!(engine.realm().vm.lazy_mem_stats().live_entries > idle.0);
    collect(&mut engine);
    collect(&mut engine);
    run(&mut engine, "var other = 7; other");
    assert_eq!(run(&mut engine, "f()"), "42");
    run(&mut engine, "f = null; 0");
    collect(&mut engine);
    let stats = engine.realm().vm.lazy_mem_stats();
    assert_eq!((stats.live_entries, stats.script_bytes), idle);
}

/// A number that is used again stands for new code. Its constants are young, although the chunks
/// around it have been there for many collections.
#[test]
fn young_collections_keep_the_constants_of_code_with_a_used_number() {
    let mut engine = engine();
    let setup = "var list = []; for (let i = 0; i < 40; i++) list.push(new Function('return 1')); \
        var last = list.pop(); list = []; 0";
    run(&mut engine, setup);
    collect(&mut engine);
    let places = engine.realm().vm.chunks.len();
    let fill = "for (let i = 0; i < 12; i++) list.push(new Function(`return 'constant ${i} of new code'`)); 0";
    run(&mut engine, fill);
    assert_eq!(
        engine.realm().vm.chunks.len(),
        places,
        "nothing was used again"
    );
    for _ in 0..2 {
        assert!(!collect_young(&mut engine).full);
        let check = "for (let i = 0; i < 100; i++) ['constant', i, 'of other code'].join(' '); \
            list.every((f, i) => f() === 'constant ' + i + ' of new code') + ',' + last()";
        assert_eq!(run(&mut engine, check), "true,1");
    }
}

/// Like the objects of a burst, its functions leave no room behind, whether they were compiled or
/// only waited for their first call.
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn a_burst_of_code_leaves_no_room_behind() {
    const LEFT: usize = 64 * 1024;
    for late in [false, true] {
        let mut engine = engine();
        if late {
            engine.realm_mut().vm.enable_lazy_compilation_forced();
        }
        collect(&mut engine);
        let room = |engine: &Engine| {
            let vm = &engine.realm().vm;
            vm.chunks.capacity_bytes() + vm.lazy_store.capacity_bytes()
        };
        let before = room(&engine);
        let functions: String = (0..10_000)
            .map(|n| format!("list.push(() => {n}); "))
            .collect();
        run(&mut engine, &format!("var list = []; {functions} 0"));
        let largest = room(&engine) - before;
        assert!(largest > 3 * LEFT, "{largest}, late: {late}");
        assert_eq!(run(&mut engine, "list[9999]()"), "9999");
        run(&mut engine, "list = null; 0");
        assert!(collect(&mut engine).chunks_freed >= 10_000);
        let left = room(&engine).saturating_sub(before);
        assert!(left < LEFT, "{largest} then {left}, late: {late}");
        assert_eq!(run(&mut engine, "(() => () => 5)()()"), "5");
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn a_large_script_collects_dead_code_before_compiling() {
    let mut engine = engine();
    run(
        &mut engine,
        "var big_src = '(function () { /* ' + ' '.repeat(260 * 1024) + ' */ return 7 })()'; 0",
    );
    collect(&mut engine);
    assert_eq!(run(&mut engine, "eval(big_src)"), "7");
    let one_round = code_bytes(&engine);
    assert!(one_round >= 256 * 1024, "{one_round}");
    let gc_after_one = engine.realm().vm.heap.gc_count();
    for _ in 0..4 {
        assert_eq!(run(&mut engine, "eval(big_src)"), "7");
    }
    assert!(engine.realm().vm.heap.gc_count() >= gc_after_one + 4);
    assert!(code_bytes(&engine) < one_round * 2);
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn pre_compile_collection_backs_off_when_it_frees_little() {
    let mut engine = engine();
    run(
        &mut engine,
        "var kept_fns = []; var keep_src = 'kept_fns.push(function () { /* ' + \
         ' '.repeat(260 * 1024) + ' */ return 1 }); kept_fns.length'; 0",
    );
    collect(&mut engine);
    assert_eq!(run(&mut engine, "eval(keep_src)"), "1");
    let gc_before = engine.realm().vm.heap.gc_count();
    assert_eq!(run(&mut engine, "eval(keep_src)"), "2");
    assert_eq!(run(&mut engine, "eval(keep_src)"), "3");
    assert_eq!(run(&mut engine, "eval(keep_src)"), "4");
    let expected_collections = if cfg!(target_arch = "wasm32") { 1 } else { 2 };
    assert_eq!(
        engine.realm().vm.heap.gc_count(),
        gc_before + expected_collections
    );
    run(&mut engine, "kept_fns = []; keep_src = ''; 0");
    collect(&mut engine);
    run(
        &mut engine,
        "var drop_src = '(function () { /* ' + ' '.repeat(260 * 1024) + ' */ return 9 })()'; 0",
    );
    assert_eq!(run(&mut engine, "eval(drop_src)"), "9");
    let after_one = engine.realm().vm.heap.gc_count();
    assert_eq!(run(&mut engine, "eval(drop_src)"), "9");
    assert_eq!(
        engine.realm().vm.heap.gc_count(),
        after_one + expected_collections
    );
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn small_eval_and_new_function_do_not_trigger_pre_compile_collections() {
    let mut engine = engine();
    run(
        &mut engine,
        "var held_big; eval('held_big = function () { /* ' + ' '.repeat(260 * 1024) + \
         ' */ return 1 }'); 0",
    );
    assert!(code_bytes(&engine) >= 256 * 1024);
    collect(&mut engine);
    let before = engine.realm().vm.heap.gc_count();
    run(
        &mut engine,
        "for (let i = 0; i < 50; i++) { new Function('return ' + i)(); eval('1 + ' + i); } 0",
    );
    assert_eq!(engine.realm().vm.heap.gc_count(), before);
}
