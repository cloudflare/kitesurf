// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async functions that wait in every kind of place, and what they leave behind. A register
//! that `await` forgot to keep shows up as a wrong value, so the rows return all they computed.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::builtins::promise::drain_microtasks;
use crate::realm::Realm;
use crate::{DefaultHost, Engine};

fn eval(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| format!("threw {error}"))
}

/// Runs `body` as an async function and returns what it returned or threw.
/// `later` gives its argument back after a turn.
fn outcome_of(body: &str) -> String {
    let mut engine = Engine::new().expect("engine");
    let setup = "var out = 'waiting', log = []; \
        async function later(v) { await null; log.push(v); return v; } \
        const bad = async v => { await null; throw v; };";
    eval(&mut engine, setup);
    let run = format!(
        "(async function (a, b) {{ {body} }})(1, 2)\
         .then(v => {{ out = String(v); }}, e => {{ out = 'rejected ' + (e.name || e); }}); 0"
    );
    let started = eval(&mut engine, &run);
    assert_eq!(started, "0", "{body}");
    eval(&mut engine, "out")
}

fn check(rows: &[(&str, &str)]) {
    let failures: Vec<String> = rows
        .iter()
        .map(|(body, expected)| (body, outcome_of(body), expected))
        .filter(|(_, actual, expected)| actual != *expected)
        .map(|(body, actual, expected)| format!("{body}\n  {actual}\n  {expected}"))
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn await_keeps_the_values_that_an_expression_has_so_far() {
    check(&[
        ("return a + await later(10) + b + await later(20)", "33"),
        (
            "return [a, await later(5), b, await later(6)].join()",
            "1,5,2,6",
        ),
        (
            "return `${a}-${await later(5)}-${b}-${await later(6)}`",
            "1-5-2-6",
        ),
        (
            "const o = { a, [await later('k')]: await later(3), b, ...await later({ z: 9 }) }; \
             return JSON.stringify(o)",
            r#"{"a":1,"k":3,"b":2,"z":9}"#,
        ),
        (
            "const f = (...all) => all.join(); \
             return f(a, await later(5), b, f(7, await later(8)))",
            "1,5,2,7,8",
        ),
        (
            "const o = { n: 3, m(x, y) { return this.n + x + y } }; \
             return o.m(await later(10), await later(100))",
            "113",
        ),
        (
            "return Math.max(a, ...await later([4, 9]), await later(5))",
            "9",
        ),
        (
            "class P { constructor(...x) { this.x = x } } return new P(a, await later(4), b).x",
            "1,4,2",
        ),
        (
            "let x; x ??= await later(4); x += await later(5); return x",
            "9",
        ),
        (
            "const o = { p: { q: 1 } }; o.p.q += await later(5); return o.p.q",
            "6",
        ),
        (
            "const o = null; return [o?.x(await later(1)), await later(2)].join()",
            ",2",
        ),
        (
            "const { x = await later(3), y: [z = await later(4)] } = { y: [] }; \
             return [x, z].join()",
            "3,4",
        ),
        (
            "return (await later(a), await later(b)) > 1 ? await later('yes') : 'no'",
            "yes",
        ),
    ]);
}

#[test]
fn await_keeps_the_state_of_the_statements_around_it() {
    check(&[
        (
            "let s = 0; for (let i = 0; i < 4; i++) { const own = i * 10; await later(i); \
             s += own + i } return s",
            "66",
        ),
        (
            "const fs = []; for (let i = 0; i < 3; i++) { await 0; fs.push(() => i++); \
             await 0; i += 0 } return fs.map(f => f() + '' + f()).join()",
            "01,12,23",
        ),
        (
            "let s = ''; for (const x of [1, 2, 3]) { if (x === 2) continue; \
             s += x + await later('a') } return s",
            "1a3a",
        ),
        (
            "let s = ''; for (const k in { p: 1, q: 2 }) s += k + await later(1); return s",
            "p1q1",
        ),
        (
            "let s = ''; outer: for (const x of [1, 2]) for await (const y of [later(3), 4]) { \
             s += `${x}${y} `; if (y === 4) continue outer } return s",
            "13 14 23 24 ",
        ),
        (
            "switch (await later(2)) { case await later(1): return 'one'; \
             case await later(2): await 0; return 'two'; default: return 'none' }",
            "two",
        ),
        (
            "try { try { return await later('r') } \
             finally { await later('f'); log.push('done') } } \
             finally { log.push(await later('g')) }",
            "r",
        ),
        (
            "var x = 1; { let x = 2; await 0; { let x = 3; await 0; } b = x } return [x, b].join()",
            "1,2",
        ),
        (
            "await 0; const seen = arguments.length + a; \
             return [seen, this === globalThis].join()",
            "3,true",
        ),
        (
            "await 0; return inner(); function inner() { return b }",
            "2",
        ),
        (
            "const f = async function (x) { await 0; let y; const z = await later(3); \
             return [x, y, z, arguments.length, arguments[4]].map(String).join() }; \
             return f(1, 2, 3, 4, 5)",
            "1,undefined,3,5,5",
        ),
        (
            "const f = async (x, ...rest) => { await 0; let y; await 0; \
             return [x, y, rest.length, rest[3]].map(String).join() }; \
             return f(1, 2, 3, 4, 5, 6, 7, 8, 9)",
            "1,undefined,8,5",
        ),
    ]);
}

#[test]
fn errors_reach_the_catch_around_the_await_or_the_promise() {
    let getter = "const p = Promise.resolve(1); \
        Object.defineProperty(p, 'constructor', { get() { throw 'ctor' } });";
    let with_getter = format!(
        "{getter} let s = ''; try {{ await 0; await p }} catch (e) {{ s = e + a }} \
         finally {{ s += await later('f') }} return s"
    );
    let uncaught = format!("{getter} await 0; await p");
    check(&[
        ("throw 'early'", "rejected early"),
        ("await 0; throw 'late'", "rejected late"),
        ("await 0; null.x", "rejected TypeError"),
        ("await bad('b')", "rejected b"),
        (
            "try { await bad('b') } catch (e) { return e + await later(a) }",
            "b1",
        ),
        (
            "let s = ''; for (const x of [1, 2, 3]) { \
             try { s += await (x === 2 ? bad(x) : later(x)) } \
             catch (e) { s += 'e' + e; await 0 } } return s + b",
            "1e232",
        ),
        (
            "try { await bad('b') } finally { await bad('c') }",
            "rejected c",
        ),
        (
            "try { return await bad('b') } finally { return await later('over') }",
            "over",
        ),
        (
            "try { await { get then() { throw 'then' } } } catch (e) { return e + b }",
            "then2",
        ),
        (
            "try { await { then() { throw 'in' } } } catch (e) { return e + b }",
            "in2",
        ),
        (with_getter.as_str(), "ctor1f"),
        (uncaught.as_str(), "rejected ctor"),
    ]);
}

/// The cache that says which prototypes have no `then` must notice when one gets it. Each row
/// asks for the usual answer first.
#[test]
fn a_then_that_appears_later_is_found() {
    let usual = "const p = Object.prototype; for (let i = 0; i < 3; i++) await { i };";
    let value = format!(
        "{usual} p.then = function (done) {{ delete p.then; done('own') }}; \
         const first = await {{}}; return [first, (await {{ k: 1 }}).k].join()"
    );
    let getter = format!(
        "{usual} Object.defineProperty(p, 'then', {{ configurable: true, \
         get() {{ delete p.then; return done => done('got') }} }}); \
         const first = await {{}}; return [first, (await {{ k: 2 }}).k].join()"
    );
    let generator = format!(
        "{usual} const it = (async function* () {{ yield 1; yield 2; yield 3 }})(); \
         await it.next(); p.then = function (done) {{ delete p.then; done('step ' + this.value) }}; \
         return [await it.next(), (await it.next()).value].join()"
    );
    check(&[
        (value.as_str(), "own,1"),
        (getter.as_str(), "got,2"),
        (generator.as_str(), "step 2,3"),
        ("return (await { then: 5 }).then", "5"),
        (
            "return await Object.create({ then(done) { done('up') } })",
            "up",
        ),
        (
            "const o = Object.create(null); o.k = 3; return (await o).k",
            "3",
        ),
    ]);
}

/// Functions with more variables than an instruction can name keep the rest elsewhere. For
/// those an `await` keeps everything.
#[test]
fn await_keeps_more_variables_than_there_are_registers() {
    for count in [60, 70, 300] {
        let names: Vec<String> = (0..count).map(|index| format!("v{index}")).collect();
        let declared: Vec<String> = (0..count)
            .map(|index| format!("let v{index} = {index};"))
            .collect();
        let body = format!(
            "{} await 0; v0 += await later(1); await 0; return [{}].reduce((x, y) => x + y)",
            declared.join(" "),
            names.join(",")
        );
        let sum = count * (count - 1) / 2 + 1;
        assert_eq!(outcome_of(&body), sum.to_string(), "{count}");
    }
}

#[test]
fn a_waiting_function_drops_what_its_expressions_left_in_registers() {
    let mut engine = Engine::new().expect("engine");
    let source = "var refs, never = new Promise(() => {}); (() => { \
        const watch = (...all) => { refs = all.map(o => new WeakRef(o)); return 1; }; \
        const f = async () => { const own = {}; const n = watch(own, {}); await never; \
            return [own, n]; }; f(); })(); 0";
    assert_eq!(eval(&mut engine, source), "0");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let alive = "refs.map(ref => ref.deref() === undefined ? 'gone' : 'kept').join()";
    assert_eq!(eval(&mut engine, alive), "kept,gone");
}

/// A variable has a register before it has a value. In test builds such a register holds a number
/// that no program here uses, and elsewhere whatever an earlier call has left in it.
#[test]
fn a_waiting_function_stores_no_register_that_was_never_written() {
    let mut engine = Engine::new().expect("engine");
    let source = "var open; const gate = () => new Promise(resolve => { open = resolve }); \
        (async (text) => { await gate(); let a = 'a'; await gate(); { let b = 'b', c = 'c'; \
            await gate(); text += a + b + c; } let d = 'd'; return text + d; })('text'); 0";
    assert_eq!(eval(&mut engine, source), "0");
    for _ in 0..3 {
        let records = engine.realm().vm.heap.generators.iter_live();
        let mut waiting: Vec<_> = records.map(|(_, data)| data.saved.clone()).collect();
        waiting.retain(|saved| !saved.is_empty());
        // The first three say where the function goes on. After them come the registers, and
        // this function never has a number in one.
        assert_eq!(waiting.len(), 1);
        let registers = &waiting[0][3..];
        let has_number = registers.iter().any(|value| value.as_i32().is_some());
        assert!(!has_number, "{registers:?}");
        eval(&mut engine, "open(); 0");
    }
}

/// Async functions are compiled at once, but the function around them may not be. What an `await`
/// keeps must not depend on when that happened.
#[test]
fn a_function_that_is_compiled_late_can_start_async_functions() {
    let source = "var out; function start(base) { const twice = n => n * 2; \
        const add = async (a, ...b) => { let sum = base; \
            for (const n of b) sum += twice(await n) + a; return sum; }; \
        return add(1, 2, Promise.resolve(3)).then(v => add(v, v)); } \
        start(10).then(v => { out = v; }); 0";
    for lazy in [false, true] {
        let mut engine = Engine::new().expect("engine");
        if lazy {
            engine.realm_mut().vm.enable_lazy_compilation_forced();
        }
        assert_eq!(eval(&mut engine, source), "0", "{lazy}");
        assert_eq!(eval(&mut engine, "out"), "76", "{lazy}");
        let (_, compiled, _) = engine.realm().vm.lazy_run_stats();
        assert!(compiled >= 1 || !lazy, "{compiled}");
    }
}

#[test]
fn a_waiting_function_keeps_only_registers_in_use_and_frees_them_at_its_end() {
    let mut engine = Engine::new().expect("engine");
    let bytes = |engine: &Engine| {
        let generators = &engine.realm().vm.heap.generators;
        assert!(generators.accounting_exact());
        generators.buffer_bytes()
    };
    let setup = "var go, gate = new Promise(resolve => { go = resolve; }), sum = 0; \
        async function add(n) { const v = await gate; sum += [n, v, n * v].length; await 0; } 0";
    assert_eq!(eval(&mut engine, setup), "0");
    let before = bytes(&engine);
    eval(&mut engine, "for (let i = 0; i < 100; i++) add(i); 0");
    let each = (bytes(&engine) - before) / 100;
    if !cfg!(feature = "gc_zeal") {
        assert!((24..=64).contains(&each), "{each}");
    }
    // No collection runs in between. The lists have to go when the functions end, and not
    // when somebody finds their records.
    eval(&mut engine, "go(1); 0");
    assert_eq!(eval(&mut engine, "sum"), "300");
    assert_eq!(bytes(&engine), before);
}

#[test]
fn settled_promises_and_finished_jobs_give_their_memory_back_at_once() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let source = "var ran = 0, go; const gate = new Promise(resolve => { go = resolve; }); \
        for (let i = 0; i < 3000; i++) gate.then(() => { ran++; }); 0";
    realm.vm.eval_source(source, host).expect("setup");
    let before = realm.vm.heap.promises.buffer_bytes();
    assert!(before >= 3000 * 20);
    realm.vm.eval_source("go(); 0", host).expect("settle");
    assert_eq!(realm.vm.heap.promises.buffer_bytes(), 0);
    assert!(realm.vm.microtasks.capacity() >= 3000);
    let ran = drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    assert_eq!(ran, 3000);
    assert_eq!(realm.vm.microtasks.capacity(), 0);
}

/// With a `then` of its own the page sees every function that the engine hands out, so all of
/// them exist and everything goes the long way. The order must not depend on that.
#[test]
fn the_shortcuts_take_as_many_turns_as_the_functions_they_replace() {
    let patch = "const then = Promise.prototype.then; \
        Promise.prototype.then = function (a, b) { return then.call(this, a, b); };";
    let ticks = "let p = Promise.resolve(); \
        for (let i = 1; i <= 12; i++) p = p.then(() => { log.push(i); });";
    let sources = [
        "Promise.all([1, wait(2), wait(1)]).then(v => log.push('all' + v));",
        "Promise.all([wait(3), fail(1)]).catch(v => log.push('no' + v));",
        "Promise.allSettled([fail(2), 1, wait(1)]).then(v => log.push(JSON.stringify(v)));",
        "Promise.any([fail(1), fail(3)]).catch(e => log.push('none' + e.errors));",
        "Promise.any([fail(1), wait(2), wait(3)]).then(v => log.push('any' + v));",
        "Promise.race([wait(2), fail(1), 3]).then(v => log.push('race' + v));",
        "Promise.all([Promise.all([wait(1)]), Promise.race([wait(2)])]) \
         .then(v => log.push('in' + v));",
        "Promise.resolve().then(() => wait(2)).then(v => log.push('chain' + v));",
        "(async () => { log.push(await wait(1)); return wait(1); })() \
         .then(v => log.push('fn' + v));",
        "(async () => { try { await fail(2); } catch (e) { log.push(e); } })() \
         .finally(() => log.push('end'));",
        "(async () => { for await (const v of [wait(1), 2]) log.push('v' + v); })();",
        "Promise.reject(4).finally(() => wait(1)).catch(e => log.push('fin' + e));",
    ];
    let log_of = |patch: &str, source: &str| {
        let mut engine = Engine::new().expect("engine");
        let script = format!(
            "var log = []; {patch} const wait = async n => {{ for (let i = 0; i < n; i++) await 0; \
             return n; }}; const fail = async n => {{ await wait(n); throw n; }}; \
             {source} {ticks} 0"
        );
        assert_eq!(eval(&mut engine, &script), "0", "{source}");
        eval(&mut engine, "log.join(' ')")
    };
    for source in sources {
        let log = log_of("", source);
        assert!(log.split(' ').count() > 12, "{source}: {log}");
        assert_eq!(log, log_of(patch, source), "{source}");
    }
}

#[test]
fn large_microtask_burst_keeps_order_across_mid_drain_gc_and_second_burst() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let setup = "var log = [], step = 0, sum = 0; \
        function queueBurst(count, tag) { \
            const p = Promise.resolve(tag); \
            const r = Promise.reject(tag * 3); \
            const onStep = v => { step++; sum += v + step; }; \
            p.then(v => { log.push('first:' + v + ':' + step); }); \
            for (let i = 0; i < count; i++) { \
                p.then(onStep); \
                if (i === 2250) { \
                    p.then(v => { log.push('mid:' + v + ':' + step); }); \
                } \
            } \
            r.catch(e => { log.push('rej:' + e + ':' + step); }); \
            p.then(v => { log.push('last:' + v + ':' + step); }); \
        } 0";
    realm.vm.eval_source(setup, host).expect("setup");

    for tag in [10, 20] {
        realm
            .vm
            .eval_source(&format!("queueBurst(4500, {tag}); 0"), host)
            .expect("queue");
        drain_microtasks(&mut realm.vm, host, 2251).expect("first half");
        realm.vm.collect_garbage(host);
        drain_microtasks(&mut realm.vm, host, usize::MAX).expect("second half");
    }

    let out = realm
        .vm
        .eval_source("step + '|' + sum + '|' + log.join(',')", host)
        .expect("result");
    let id = out.as_string().expect("string");
    let text = realm.vm.heap.strings.to_rust_string_lossy(id);
    assert_eq!(
        text,
        "9000|40639500|first:10:0,mid:10:2251,rej:30:4500,last:10:4500,\
         first:20:4500,mid:20:6751,rej:60:9000,last:20:9000"
    );
}

fn run_injected(mode: &str, body: &str, action: &str, arg: &str) -> String {
    let mut engine = Engine::new().expect("engine");
    let call = format!("it.{action}({arg})");
    let source = match mode {
        "generator" => format!(
            "var out = 'waiting', log = []; \
             function* g() {{ {body} }} \
             try {{ const it = g(); it.next(); const r = {call}; \
             out = String(r.value) + ':' + r.done; }} \
             catch (e) {{ out = 'threw ' + e; }} \
             out += '|' + log.join(','); 0"
        ),
        "async_generator" => format!(
            "var out = 'waiting', log = []; \
             (async function() {{ try {{ const it = (async function*() {{ {body} }})(); \
             await it.next(); const r = await {call}; \
             out = String(r.value) + ':' + r.done; }} \
             catch (e) {{ out = 'threw ' + e; }} \
             out += '|' + log.join(','); }})(); 0"
        ),
        _ => unreachable!(),
    };
    assert_eq!(eval(&mut engine, &source), "0", "{mode} {body}");
    eval(&mut engine, "out")
}

#[test]
fn throw_and_return_at_a_yield_in_try_catch_and_finally() {
    let rows: &[(&str, &str, &str, &str, &str)] = &[
        (
            "throw in try",
            "try { yield 1; log.push('after'); } \
             catch (e) { log.push('catch ' + e); return 'C'; } finally { log.push('fin'); }",
            "throw",
            "'boom'",
            "C:true|catch boom,fin",
        ),
        (
            "return in try",
            "try { yield 1; log.push('after'); } finally { log.push('fin'); } return 'R';",
            "return",
            "'V'",
            "V:true|fin",
        ),
        (
            "return overridden in finally",
            "try { yield 1; } finally { log.push('fin'); return 'F'; }",
            "return",
            "'V'",
            "F:true|fin",
        ),
        (
            "throw in catch",
            "try { throw 'first'; } catch (e) { log.push('catch ' + e); yield 1; \
             log.push('after'); } return 'end';",
            "throw",
            "'boom'",
            "threw boom|catch first",
        ),
        (
            "return in catch",
            "try { throw 'first'; } catch (e) { yield 1; log.push('after'); } \
             finally { log.push('fin'); }",
            "return",
            "'V'",
            "V:true|fin",
        ),
        (
            "throw in finally",
            "try { yield 1; } finally { log.push('fin'); yield 2; }",
            "throw",
            "'boom'",
            "2:false|fin",
        ),
    ];
    let mut failures = Vec::new();
    for &(risk, body, action, arg, expected) in rows {
        for mode in ["generator", "async_generator"] {
            let actual = run_injected(mode, body, action, arg);
            if actual != expected {
                failures.push(format!("{risk} [{mode}]: {actual} != {expected}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
