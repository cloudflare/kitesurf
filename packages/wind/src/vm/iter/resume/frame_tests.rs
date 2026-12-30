// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frames of generators among those of other functions. Registers above the running function
//! hold leftovers, so each case also runs with collections between and within its steps.

use alloc::format;
use alloc::string::ToString;

use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

fn native_collect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

/// `gc` also creates objects in the place of those that it freed. A register or a saved value
/// that still refers to one of these then gives a wrong result.
const HELPERS: &str = "
    var junk, gc = () => { collect(); junk = Array.from({ length: 20 }, (_, i) => ({ junk: i })) };
    var box = (v) => ({ v });
    var ids = function* () { let n = box(0); while (n.v < 9) { n = box(n.v + 1); yield n } };
    0";

fn engine() -> Engine {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("collect");
    let function = vm.register_native(atom, native_collect);
    vm.declare_global(atom, function, true);
    engine.eval_script(HELPERS).expect("helpers");
    engine
}

fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        let source = format!("(() => {{ {body} }})()");
        for source in [source.replace("gc()", "0"), source] {
            let actual = engine().eval_script(&source);
            let actual = actual.unwrap_or_else(|error| error.to_string());
            assert_eq!(actual, *expected, "{source}");
        }
    }
}

/// Runs what `setup` calls `make` once with calls of `next`, once with a loop, and once with a
/// spread, where the generator is the only one that collects.
fn check_all_ways(cases: &[(&str, &str)]) {
    for (setup, expected) in cases {
        let body = format!(
            "{setup}
             const steps = () => {{ const l = [], it = make(); for (let r; gc(), !(r = it.next()).done;) {{ gc(); l.push(r.value) }} return l }};
             const loop = () => {{ const l = []; for (const v of make()) {{ gc(); l.push(v) }} return l }};
             const all = [steps, loop, () => [...make()]].map((way) => way().join('|'));
             return all.every((text) => text === all[0]) ? all[0] : all.join(' # ')"
        );
        check(&[(&body, expected)]);
    }
}

#[test]
fn extra_arguments_stay_with_a_generator() {
    check_all_ways(&[
        (
            "const g = function* (a) { yield a.v; gc(); let b; yield [typeof b, arguments.length, arguments[3].v].join(); gc(); yield arguments[1].v + a.v };
             const make = () => g(box(1), box(2), box(3), box(4));",
            "1|undefined,4,4|3",
        ),
        (
            "const g = function* (a, ...rest) { yield rest.length; gc(); yield rest[2].v + a.v }; const make = () => g(box(1), box(2), box(3), box(4));",
            "3|5",
        ),
        (
            "const g = function* () { let a, b; yield [a, b].map(String).join(); a = box(5); gc(); yield a.v }; const make = () => g(box(1), box(2), box(3));",
            "undefined,undefined|5",
        ),
        (
            "const show = (...l) => l.map((o) => o.v).join('');
             const g = function* () { yield 0; gc(); yield show.apply(null, arguments); gc(); yield show(...arguments) };
             const make = () => g(box(1), box(2), box(3));",
            "0|123|123",
        ),
        (
            "const g = function* (a) { yield a.v; gc(); yield this.v + a.v }; const list = [box(1), ...Array(70).fill(box(2))]; const make = () => g.apply(box(6), list);",
            "1|7",
        ),
    ]);
}

#[test]
fn parameters_with_code_reach_the_body() {
    const SETUP: &str = "const slow = (v) => { gc(); return box(v) };
        const g = function* (a = slow(1), { b } = { b: slow(2) }, c = () => a.v + b.v) { yield c(); gc(); a = slow(5); yield c() };";
    for (call, expected) in [
        ("g()", "3|7"),
        ("g(box(10))", "12|7"),
        (
            "g(undefined, { b: box(4) }, undefined, box(8), box(9))",
            "5|9",
        ),
    ] {
        check_all_ways(&[(&format!("{SETUP} const make = () => {call};"), expected)]);
    }
}

#[test]
fn a_caller_catches_what_a_generator_throws() {
    check(&[
        (
            "const g = function* () { const own = box(1); yield own.v; gc(); throw own }, it = g(), seen = [];
             for (let i = 0; i < 3; i++) try { gc(); const r = it.next(); seen.push(r.value, r.done) } catch (e) { gc(); seen.push('caught' + e.v) }
             return seen.join()",
            "1,false,caught1,,true",
        ),
        (
            "const g = function* () { const own = box(1); yield own.v; gc(); throw own }, seen = [], kept = box('kept');
             try { for (const v of g()) { gc(); seen.push(v) } } catch (e) { gc(); seen.push(e.v) }
             try { [...g()] } catch (e) { gc(); seen.push(e.v) } return [...seen, kept.v].join()",
            "1,1,1,kept",
        ),
        (
            "const its = [], start = (it) => (its.push(it), it), fail = () => { gc(); throw box('deep') };
             const inner = function* () { yield 1; fail() }, middle = function* () { for (const v of start(inner())) yield v };
             const outer = function* () { yield* start(middle()) }, seen = [], kept = box('kept');
             try { for (const v of start(outer())) seen.push(v) } catch (e) { gc(); seen.push(e.v) }
             return [...seen, kept.v, its.length, ...its.map((it) => it.next().done)].join()",
            "1,deep,kept,3,true,true,true",
        ),
    ]);
    check_all_ways(&[(
        "const inner = function* () { yield box(1); gc(); null.x }, middle = function* () { for (const o of inner()) yield o.v };
         const make = function* () { const kept = box(7); try { yield* middle() } catch (e) { gc(); yield e.name + kept.v } };",
        "1|TypeError7",
    )]);
}

#[test]
fn constructors_and_callbacks_take_steps() {
    check(&[
        (
            "const it = ids();
             class A { x = it.next().value; constructor(...rest) { this.y = it.next().value; gc(); this.rest = rest } }
             class B extends A { z = it.next().value; constructor(a, b) { gc(); super(a, b, a); this.w = it.next().value } }
             const show = (o) => [o.x.v, o.y.v, o.z?.v, o.w?.v, ...o.rest.map((r) => r.v)].join('');
             const a = new A(box('p'), box('q')); gc(); const b = new B(box('r'), box('s')); gc(); return show(a) + '|' + show(b)",
            "12pq|3456rsr",
        ),
        (
            "const it = ids(), sums = [box(10), box(20), box(30)].map((o) => { gc(); const n = it.next().value; gc(); return n.v + o.v });
             return sums.join() + '|' + 'abc'.replace(/./g, (c) => { gc(); return c + it.next().value.v })",
            "11,22,33|a4b5c6",
        ),
        (
            "const it = ids(), o = { get x() { gc(); return it.next().value.v } }; return [o.x, `${o.x}${o.x}`, Math.max(o.x, o.x)].join()",
            "1,23,5",
        ),
    ]);
    check_all_ways(&[(
        "const g = function* (it) { const kept = box('k'); yield [1, 2].map(() => { gc(); return it.next().value.v }).join('') + kept.v; yield it.next().value.v };
         const make = () => g(ids());",
        "12k|3",
    )]);
}

#[test]
fn a_generator_can_be_left_in_the_middle_of_a_loop_over_another() {
    const LOG: &str = "const log = [];
        const inner = function* () { const own = box('i'); try { yield own; yield own } finally { gc(); log.push('closed ' + own.v) } };
        const outer = function* () { const kept = box('o'); try { for (const o of inner()) { gc(); yield o.v + kept.v } } finally { log.push('outer ' + kept.v) } };";
    for (body, expected) in [
        (
            "const a = outer(); log.push(a.next().value); gc(); const r = a.return(box('r')); log.push(r.value.v, r.done);",
            "io,closed i,outer o,r,true",
        ),
        (
            "for (const v of outer()) { gc(); log.push(v); break }",
            "io,closed i,outer o",
        ),
        (
            "const [first] = outer(); log.push(first);",
            "closed i,outer o,io",
        ),
        (
            "let left = outer(); log.push(left.next().value); left = null; gc(); log.push('left');",
            "io,left",
        ),
        (
            "const bad = (function* () { for (const o of inner()) { gc(); throw box('x' + o.v) } })();
             try { bad.next() } catch (e) { gc(); log.push(e.v) } log.push(bad.next().done);",
            "closed i,xi,true",
        ),
    ] {
        check(&[(&format!("{LOG} {body} return log.join()"), expected)]);
    }
}

#[test]
fn generators_that_were_left_are_freed_together() {
    let mut engine = engine();
    let mut live = |source: &str| {
        engine.eval_script(source).expect(source);
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        assert_eq!(vm.heap.miscounted(), []);
        vm.heap.generators.live_len()
    };
    let before =
        live("var nest = function* (...rest) { for (const o of ids()) yield [o, rest] }; 0");
    assert_eq!(live("var it = nest(1, 2, 3); it.next(); 0"), before + 2);
    assert_eq!(live("it.next(); it = null; 0"), before);
}

/// The registers that a generator gets have just been used for sixty references to an object.
/// It has not written most of them yet when it suspends.
#[test]
fn a_generator_does_not_keep_what_was_in_its_registers_before() {
    let locals = "0,".repeat(50);
    for parameters in ["", "a = 1", "...rest"] {
        let source = format!(
            "var ref, it, big = function* ({parameters}) {{ yield 1; yield [{locals}] }};
             var use = function () {{ return arguments.length }};
             (() => {{ const o = {{}}; ref = new WeakRef(o); use.apply(null, Array(60).fill(o)) }})();
             it = big(); it.next().value"
        );
        let mut engine = engine();
        assert_eq!(engine.eval_script(&source).expect("setup"), "1");
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        let gone = engine.eval_script("ref.deref() === undefined");
        assert_eq!(gone.expect("deref"), "true", "({parameters})");
        let rest = engine.eval_script("it.next().value.length").expect("rest");
        assert_eq!(rest, "50");
    }
}

#[test]
fn fused_yield_star_edge_cases() {
    check(&[
        (
            "function* leaf(x) { return x + 1 } function* outer() { return yield* leaf(41) }
             return outer().next().value",
            "42",
        ),
        (
            "const box = { *leaf(x) { return x + 1 } }; function* outer() { return yield* box.leaf(41) }
             return outer().next().value",
            "42",
        ),
        (
            "function* leaf(a, b) { return typeof a + ':' + typeof b }
             function* outer() { return yield* leaf(7) }
             return outer().next().value",
            "number:undefined",
        ),
        (
            "function* leaf(a) { return a + 1 }
             function* outer() { return yield* leaf(1, 2, 3) }
             return outer().next().value",
            "2",
        ),
        (
            "function* leaf(a) { let x = a.v; const f = () => x; gc(); return f() }
             function* outer() { return yield* leaf(box(9)) }
             return outer().next().value",
            "9",
        ),
        (
            "function* inner(a) { gc(); const b = yield a + 1; gc(); return b + 2 }
             function* outer() { const r = yield* inner(5); return r * 3 }
             const it = outer(); const a = it.next(); const b = it.next(10);
             return [a.value, b.value, b.done].join()",
            "6,36,true",
        ),
        (
            "function* c() { return 7 } function* b() { return (yield* c()) + 1 }
             function* a() { return (yield* b()) * 2 }
             const r = a().next(); return [r.value, r.done].join()",
            "16,true",
        ),
        (
            "function* c() { yield 1; yield 2; return 3 }
             function* b() { const r = yield* c(); yield r; return r + 1 }
             function* a() { const r = yield* b(); return r * 10 }
             const it = a(); const out = [];
             let r = it.next();
             while (!r.done) { out.push(r.value); r = it.next() }
             out.push(r.value); return out.join()",
            "1,2,3,40",
        ),
        (
            "function* c() { return 4 }
             function* b() { yield* [1, 2, 3]; return yield* c() }
             function* a() { return yield* b() }
             const it = a(); const out = [];
             let r = it.next();
             while (!r.done) { out.push(r.value); r = it.next() }
             out.push(r.value); return out.join()",
            "1,2,3,4",
        ),
        (
            "const log = []; function* inner() { return 'v' }
             function* outer() { try { return yield* inner() } finally { log.push('fin') } }
             const r = outer().next(); return [r.value, r.done, log.join()].join('|')",
            "v|true|fin",
        ),
        (
            "const log = [];
             function* inner() { try { yield 1; yield 2 } finally { log.push('innerfin') } }
             function* outer() { try { yield* inner() } finally { log.push('fin') } }
             const it = outer(); const a = it.next(); const r = it.return('stop');
             return [a.value, r.value, r.done, log.join()].join('|')",
            "1|stop|true|innerfin,fin",
        ),
        (
            "const log = [];
             function* inner() { try { yield 1; yield 2 } catch (e) { log.push('innercatch:' + e); return 'recovered' } finally { log.push('innerfin') } }
             function* outer() { try { return yield* inner() } catch (e) { log.push('outercatch:' + e); return 'outer' } finally { log.push('fin') } }
             const it = outer(); const a = it.next(); const r = it.throw('err');
             return [a.value, r.value, r.done, log.join()].join('|')",
            "1|recovered|true|innercatch:err,innerfin,fin",
        ),
        (
            "const log = [];
             function* inner() { yield 1; yield 2 }
             function* outer() { try { return yield* inner() } finally { log.push('fin') } }
             const it = outer(); const a = it.next(); const r = it.return('stop');
             return [a.value, r.value, r.done, log.join()].join('|')",
            "1|stop|true|fin",
        ),
        (
            "const log = [];
             function* inner() { yield 1; yield 2 }
             function* outer() { try { return yield* inner() } catch (e) { log.push('catch:' + e); return 'caught' } finally { log.push('fin') } }
             const it = outer(); const a = it.next(); const r = it.throw('err');
             return [a.value, r.value, r.done, log.join()].join('|')",
            "1|caught|true|catch:err,fin",
        ),
        (
            "const log = [];
             function* inner() { try { yield 1; yield 2 } finally { log.push('innerfin') } }
             function* outer() { try { yield* inner() } catch (e) { log.push('outercatch:' + e); return 'caught' } finally { log.push('fin') } }
             const it = outer(); const a = it.next(); const r = it.throw('err');
             return [a.value, r.value, r.done, log.join()].join('|')",
            "1|caught|true|innerfin,outercatch:err,fin",
        ),
        (
            "function* inner() { gc(); throw 'boom' }
             function* outer() { try { yield* inner() } catch (e) { return 'caught:' + e } }
             const r = outer().next(); return [r.value, r.done].join('|')",
            "caught:boom|true",
        ),
        (
            "function* inner() { gc(); throw 'boom' }
             function* outer() { yield* inner() }
             const it = outer(); let first;
             try { it.next() } catch (e) { first = 'threw:' + e }
             return [first, it.next().done].join('|')",
            "threw:boom|true",
        ),
        (
            "const inner = function* () { return 1 };
             inner.prototype.next = () => ({ value: 77, done: true });
             function* outer() { return yield* inner() }
             const r = outer().next(); return [r.value, r.done].join('|')",
            "77|true",
        ),
        (
            "const genProto = Object.getPrototypeOf(function*() {}.prototype);
             const original = genProto.next;
             function* inner() { return 5 }
             function* outer() { return yield* inner() }
             const it = outer();
             genProto.next = function() { return { value: 88, done: true } };
             try { const r = original.call(it, undefined); return [r.value, r.done].join('|') }
             finally { genProto.next = original }",
            "88|true",
        ),
        (
            "function* sloppy() { return typeof this + ':' + Number(this) }
             function* sloppyThis() { return this === globalThis }
             function* outer(v) { return yield* sloppy.call(v) }
             function* outerNull() { return yield* sloppyThis.call(null) }
             return [outer(42).next().value, outerNull().next().value].join('|')",
            "object:42|true",
        ),
        (
            "function* strict() { 'use strict'; return typeof this + ':' + this }
             function* outer() { return yield* strict.call(42) }
             return outer().next().value",
            "number:42",
        ),
        (
            "function* leaf(x) { if (x < 2) yield x; return x + 10 }
             function* mid() { return yield* leaf(1) }
             function* outer() { const r = yield* mid(); yield r; yield* leaf(3) }
             return [...outer()].join()",
            "1,11",
        ),
        (
            "function* leaf() { return 7 } function* mid() { return yield* leaf() }
             function* outer() { yield 1; yield yield* mid(); return 9 }
             return [...outer()].join()",
            "1,7",
        ),
        (
            "function* rec() { yield* rec() }
             try { rec().next(); return 'no' } catch (e) { return e.name }",
            "RangeError",
        ),
    ]);
}

#[test]
fn parked_fast_path_state_and_spill_transitions() {
    for (body, expected) in [
        (
            "let it, out = [];
             function* g() {
                 try { it.next(); } catch (e) { out.push(e.name); }
                 yield 1; yield 2; yield 3;
             }
             it = g();
             for (const v of it) {
                 out.push(v);
                 if (v === 1) { const mid = it.next(); out.push('m:' + mid.value + ':' + mid.done); }
             }
             out.push(it.next().done);
             return out.join(',');",
            "TypeError,1,m:2:false,3,true",
        ),
        (
            "let it, log = [];
             function* g() { try { for (let i = 1; i <= 4; i++) yield box(i); } finally { log.push('fin'); } }
             const keep = (x) => x.v * 10;
             it = g();
             for (const o of it) { log.push(keep(o)); if (o.v === 2) gc(); if (o.v === 3) break; }
             log.push(it.next().done);
             return log.join(',');",
            "10,20,30,fin,true",
        ),
        (
            "let it, log = [];
             function* g() { try { yield 1; yield 2; yield 3; } catch (e) { log.push('in:' + e); yield 9; } }
             it = g(); it.return = undefined;
             try { for (const v of it) { log.push(v); if (v === 1) throw 'x'; } }
             catch (e) { log.push('out:' + e); }
             const thrown = it.throw('boom');
             log.push(thrown.value, thrown.done);
             for (const v of it) log.push(v);
             return log.join(',');",
            "1,out:x,in:boom,9,false",
        ),
        (
            "let log = [];
             function* g1() { yield 1; yield 2; }
             function* g2() { yield 10; yield 20; }
             const a = g1(); const orig = a.next; let calls = 0;
             a.next = function () { calls++; return orig.call(this); };
             for (const v of a) log.push(v);
             for (const v of g2()) { for (const w of g1()) log.push(v + w); }
             log.push('c:' + calls);
             return log.join(',');",
            "1,2,11,12,21,22,c:3",
        ),
    ] {
        let wrapped = format!("(() => {{ {body} }})()");
        for source in [wrapped.replace("gc()", "0"), wrapped] {
            let mut eng = engine();
            let actual = eng.eval_script(&source).unwrap_or_else(|e| e.to_string());
            assert_eq!(actual, expected, "{source}");
            assert!(eng.realm().vm.parked_gen.is_none(), "{source}");
        }
    }
}

#[test]
fn parked_running_cache_transitions() {
    for (body, expected) in [
        (
            "const deep = (k) => (k <= 0 ? 1 : 1 + deep(k - 1));
             function* g() {
                 for (let i = 1; i <= 6; i++) {
                     if (i === 4) deep(40);
                     yield box(i);
                 }
             }
             const pred = (o) => o.v % 2 === 1;
             const out = [];
             for (const o of g()) {
                 if (o.v === 2) gc();
                 out.push(o.v + (pred(o) ? 'o' : 'e'));
             }
             return out.join(',');",
            "1o,2e,3o,4e,5o,6e",
        ),
        (
            "const out = [];
             function* withArgs() {
                 yield 1;
                 yield 2;
                 yield Object.keys(arguments).length;
                 yield 4;
             }
             for (const v of withArgs(10, 20)) out.push('a' + v);
             function* withUpval() {
                 let x = 10;
                 yield 1;
                 yield 2;
                 const fn = () => x;
                 x = 11;
                 yield fn();
                 yield 4;
             }
             for (const v of withUpval()) out.push('u' + v);
             return out.join(',');",
            "a1,a2,a2,a4,u1,u2,u11,u4",
        ),
        (
            "function* emptyGen() { if (false) yield 0; }
             function* innerGen() { yield 10; yield 20; }
             function* outer() {
                 yield 1;
                 yield 2;
                 for (const v of emptyGen()) yield v;
                 yield 3;
                 for (const v of innerGen()) yield v;
                 yield 4;
             }
             const out = [];
             for (const v of outer()) out.push(v);
             return out.join(',');",
            "1,2,3,10,20,4",
        ),
        (
            "function* g() { for (let i = 0; i < 6; i++) yield i; }
             const it = g();
             it.return = undefined;
             const out = [];
             for (const v of it) { out.push('a' + v); if (v === 1) break; }
             for (const v of it) { out.push('b' + v); if (v === 4) break; }
             out.push('n' + it.next().value);
             out.push('d' + it.next().done);
             return out.join(',');",
            "a0,a1,b2,b3,b4,n5,dtrue",
        ),
        (
            "const out = [];
             function* g1() { yield 1; yield 2; throw 'boom'; }
             const it1 = g1();
             try { for (const v of it1) out.push(v); } catch (e) { out.push('c:' + e); }
             out.push('d1:' + it1.next().done);
             function* g2() {
                 yield 1; yield 2;
                 try { throw 'in'; } catch (e) { out.push('k:' + e); }
                 yield 3; yield 4;
             }
             for (const v of g2()) out.push(v);
             return out.join(',');",
            "1,2,c:boom,d1:true,1,2,k:in,3,4",
        ),
        (
            "const log = [];
             function* g() {
                 try { yield 1; yield 2; yield 3; }
                 finally { log.push('fin'); }
             }
             const it = g();
             for (const v of it) {
                 log.push('v' + v);
                 if (v === 2) {
                     const r = it.return('end');
                     log.push('r:' + r.value + ':' + r.done);
                     break;
                 }
             }
             log.push('after:' + it.next().done);
             return log.join(',');",
            "v1,v2,fin,r:end:true,after:true",
        ),
    ] {
        let wrapped = format!("(() => {{ {body} }})()");
        for source in [wrapped.replace("gc()", "0"), wrapped] {
            let mut eng = engine();
            let actual = eng.eval_script(&source).unwrap_or_else(|e| e.to_string());
            assert_eq!(actual, expected, "{source}");
            let vm = &mut eng.realm_mut().vm;
            assert!(vm.parked_gen.is_none(), "{source}");
            assert!(vm.heap.miscounted().is_empty(), "{source}");
        }
    }
}
