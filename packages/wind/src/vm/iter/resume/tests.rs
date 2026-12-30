// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::compiler::evict_chunk;
use crate::counters::{Event, total};
use crate::error::JsError;
use crate::host::{CodeStore, HostHooks};
use crate::value::Value;
use crate::vm::Vm;
use crate::{DefaultHost, Engine, eval_fresh};

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let actual = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, *expected, "{source}");
    }
}

#[test]
fn user_iterators_and_check_object_fast_paths() {
    check(&[
        (
            "(() => { const log = []; const it = { [Symbol.iterator]() { let i = 0; return { next() { log.push('n' + i); if (i === 2) return { value: 99, done: true }; return { value: i++, done: false }; } }; } }; for (const v of it) log.push('v' + v); return log.join(','); })()",
            "n0,v0,n1,v1,n2",
        ),
        (
            "(() => { const errs = []; for (const bad of [null, undefined, 42, 'x']) { const it = { [Symbol.iterator]() { return { next: () => bad }; } }; try { for (const v of it) errs.push('body:' + v); } catch (e) { errs.push(e.name); } } return errs.join(','); })()",
            "TypeError,TypeError,TypeError,TypeError",
        ),
        (
            "(() => { const errs = []; const genNext = (function* () {})().next; for (const next of [null, 42, genNext]) { const it = { [Symbol.iterator]() { return { next }; } }; try { for (const v of it) errs.push('body:' + v); } catch (e) { errs.push(e.name); } } return errs.join(','); })()",
            "TypeError,TypeError,TypeError",
        ),
        (
            "(() => { const a = [], b = [], c = [], d = [], log = []; for (const v of [1, 2].values()) a.push(v); for (const v of new Set([3, 4]).values()) b.push(v); for (const v of new Map([['k', 5]]).values()) c.push(v); const inner = [6, 7].values(); const proxy = new Proxy(inner, { get(t, p) { log.push(String(p)); const v = Reflect.get(t, p, t); return typeof v === 'function' ? v.bind(t) : v; } }); for (const v of { [Symbol.iterator]: () => proxy }) d.push(v); return [a.join(), b.join(), c.join(), d.join(), log.join()].join('|'); })()",
            "1,2|3,4|5|6,7|next",
        ),
    ]);
}

/// All ways to take the values of a generator. The last two call `next` from native code, so
/// they leave the interpreter loop for all steps or for every other one.
const WAYS: &str = "
    const ways = [
        (g) => [...g()],
        (g) => { const l = []; for (const v of g()) l.push(v); return l },
        (g) => { const l = [], it = g(); for (let r; !(r = it.next()).done;) l.push(r.value); return l },
        (g) => Array.from(g()),
        (g) => { const s = []; new Map(Array.from(g(), (v, i) => [i, v])).forEach((v) => s.push(v)); return s },
        (g) => { const l = [], it = g(); for (let r; !(r = Reflect.apply(it.next, it, [])).done;) l.push(r.value); return l },
        (g) => { const l = [], it = g(); for (let r; !(r = l.length % 2 ? it.next() : Reflect.apply(it.next, it, [])).done;) l.push(r.value); return l },
    ];
    const show = (way) => { try { return way(g).map(String).join('|') } catch (e) { return 'threw ' + (e.name ?? e) } };
";

fn check_all_ways(cases: &[(&str, &str)]) {
    for (setup, expected) in cases {
        let source = format!(
            "(() => {{ {WAYS} {setup}; const all = ways.map(show);
             return all.every((text) => text === all[0]) ? all[0] : all.join(' # ') }})()"
        );
        let actual = eval_fresh(&source).unwrap_or_else(|error| panic!("{setup}: {error}"));
        assert_eq!(actual, *expected, "{setup}");
    }
}

/// How many nested loops and objects `f` needs for a hundred more steps. What it needs once
/// is in both runs, so it does not count.
fn cost_of_hundred(setup: &str) -> [u64; 2] {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(setup).expect(setup);
    let mut run = |steps: u32| {
        let loops = total(Event::NestedRun);
        let objects = engine.realm().vm.heap.alloc_count();
        engine.eval_script(&format!("f({steps})")).expect(setup);
        let objects = engine.realm().vm.heap.alloc_count() - objects;
        [u64::from(total(Event::NestedRun) - loops), objects]
    };
    run(10);
    let [short, long] = [run(10), run(110)];
    [long[0] - short[0], long[1] - short[1]]
}

#[test]
fn steps_need_neither_a_nested_loop_nor_an_object() {
    const COUNT: &str = "function* count(n) { for (let i = 0; i < n; i++) yield i }";
    for (body, cost) in [
        (
            "let s = 0; for (const v of count(n)) s += v; return s",
            [0, 0],
        ),
        ("return [...count(n)].length", [0, 0]),
        ("return Math.max(...count(n))", [0, 0]),
        (
            "function* outer() { yield* count(n) } let s = 0; for (const v of outer()) s += v; return s",
            [0, 0],
        ),
        (
            "function* outer() { yield* count(n); yield* count(3) } return [...outer(), ...outer()].length",
            [0, 0],
        ),
        (
            "const l = Array(n).fill(1); function* outer() { yield* l } let s = 0; for (const v of outer()) s += v; return s",
            [0, 0],
        ),
        (
            "function* doubled() { for (const v of count(n)) yield v * 2 } let s = 0; for (const v of doubled()) s += v; return s",
            [0, 0],
        ),
        (
            "const it = count(n); let s = 0; for (let r; !(r = it.next()).done;) s += r.value; return s",
            [0, 100],
        ),
        ("return Array.from(count(n)).length", [0, 0]),
        ("return new Set(count(n)).size", [100, 0]),
        ("for (let i = 0; i < n; i++) count(i); return 0", [0, 100]),
    ] {
        let setup = format!("{COUNT} function f(n) {{ {body} }}");
        assert_eq!(cost_of_hundred(&setup), cost, "{body}");
    }
}

#[test]
fn direct_yield_star_without_yield_allocates_no_generator() {
    let function_setup = "
        function* leaf(x) { return x + 1 }
        function* outer(n) { let s = 0; for (let i = 0; i < n; i++) s += yield* leaf(i); yield s }
        function f(n) { let s = 0; for (const v of outer(n)) s += v; return s }";
    assert_eq!(cost_of_hundred(function_setup), [0, 0]);
    let method_setup = "
        const box = { *leaf(x) { return x + 1 } };
        function* outer(n) { let s = 0; for (let i = 0; i < n; i++) s += yield* box.leaf(i); yield s }
        function f(n) { let s = 0; for (const v of outer(n)) s += v; return s }";
    assert_eq!(cost_of_hundred(method_setup), [0, 0]);
}

/// Most steps are a `yield` to a spread, a loop or a call right below. The general way does
/// several times as much, and nothing but a count tells when a step falls back to it.
#[test]
fn most_steps_take_the_short_way() {
    const COUNT: &str = "function* count(n) { for (let i = 0; i < n; i++) yield i }";
    for (body, is_short) in [
        (
            "let s = 0; for (const v of count(n)) s += v; return s",
            true,
        ),
        (
            "const it = count(n); let s = 0; for (let r; !(r = it.next()).done;) s += r.value; return s",
            true,
        ),
        (
            "function* sums() { let s = 0; while (true) s += yield s } const it = sums(); it.next(); let s; for (let i = 0; i < n; i++) s = it.next(i).value; return s",
            true,
        ),
        (
            "function* doubled() { for (const v of count(n)) yield v * 2 } let s = 0; for (const v of doubled()) s += v; return s",
            true,
        ),
        (
            "function* many(a, b, c) { for (let i = 0; i < n; i++) yield Math.max.apply(null, [i, i]) } let s = 0; for (const v of many()) s += v; return s",
            true,
        ),
        (
            "function* shared() { for (let i = 0; i < n; i++) { const get = () => i; yield get } } let s = 0; for (const get of shared()) s += get(); return s",
            false,
        ),
        (
            "function* outer() { yield* count(n) } let s = 0; for (const v of outer()) s += v; return s",
            false,
        ),
        ("return [...count(n)].length", true),
        ("return Array.from(count(n)).length", true),
    ] {
        let mut engine = Engine::new().expect("engine");
        let setup = format!("{COUNT} function f(n) {{ {body} }}");
        engine.eval_script(&setup).expect(body);
        let mut unusual = |steps: u32| {
            let before = total(Event::UnusualStep);
            engine.eval_script(&format!("f({steps})")).expect(body);
            total(Event::UnusualStep) - before
        };
        let more = unusual(110) - unusual(10);
        assert_eq!(more == 0, is_short, "{body}: {more}");
    }
}

#[test]
fn for_of_loop_with_large_body_and_yield_after_delegate() {
    check(&[
        (
            "function* g(n) { for (let i = 0; i < n; i++) yield i }
             let s = 0; for (const v of g(20)) s += v; s",
            "190",
        ),
        (
            "function* inner() { yield 1 } function* outer() { yield* inner(); yield 2; yield 3 }
             const it = outer();
             [it.next().value, it.next().value, it.next().value, it.next().done].join()",
            "1,2,3,true",
        ),
        (
            "function* g() { yield 1 } g();
             g.prototype = Object.create(Object.getPrototypeOf(g).prototype);
             g.prototype.tag = 7;
             const it = g(); [it.tag, it.next().value].join()",
            "7,1",
        ),
    ]);
}

/// The short way leaves the list of saved registers as it is, and the general way cuts it. A
/// generator can change between them at every step, and collections come in between.
#[test]
fn a_generator_can_change_between_the_ways_at_every_step() {
    let mut engine = Engine::new().expect("engine");
    let setup = "
        var g = function* (a, b) {
            const own = { v: a.v + b.v }; let got = yield own.v; const all = [got];
            for (let i = 0; i < 40; i++) {
                const kept = { v: i }; got = i % 5 ? yield kept.v : yield* [kept.v];
                if (got) all.push(got.v);
            }
            const read = () => all.length; yield read; all.push(own); yield read() + a.v;
        };
        var it = g({ v: 1 }, { v: 2 });
        var ways = [
            () => it.next({ v: 'n' }).value,
            () => { for (const v of { [Symbol.iterator]: () => ({ next: () => it.next() }) }) return v },
            () => Reflect.apply(it.next, it, [{ v: 'r' }]).value,
            () => { const [v] = { [Symbol.iterator]: () => it, __proto__: null }; return v },
            () => { for (const v of it) return v },
        ];
        it.return = undefined; 0";
    engine.eval_script(setup).expect("setup");
    for step in 0..41 {
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        let way = [0, 4, 4, 0, 2, 4, 3, 1][step % 8];
        let value = engine.eval_script(&format!("String(ways[{way}]())"));
        let expected = if step == 0 { 3 } else { step - 1 };
        assert_eq!(value.expect("step"), expected.to_string(), "{step}");
    }
    let rest = "const [read] = [it.next().value]; const before = read(); [typeof read, it.next().value === before + 2, it.next().done].join()";
    let rest = engine.eval_script(rest).expect("rest");
    assert_eq!(rest, "function,true,true");
}

#[test]
fn the_buffers_of_a_generator_last_for_all_its_steps() {
    for source in [
        "function* g() { for (let i = 0;; i++) yield i }",
        "function* g() { let n = 0; const get = () => n; while (true) { yield get; n++ } }",
        "function* h() { for (let i = 0;; i++) yield i } function* g() { yield* h() }",
        "function* g() { yield 1; yield 2; while (true) yield Math.max.apply(null, Array(60).fill(1)) }",
    ] {
        let mut engine = Engine::new().expect("engine");
        let setup = format!("{source} var it = g(); it.next(); it.next(); 0");
        engine.eval_script(&setup).expect(source);
        let before = engine.realm().vm.heap.generators.buffer_bytes();
        let steps = "for (let i = 0; i < 100; i++) it.next(); 0";
        engine.eval_script(steps).expect(source);
        let after = engine.realm().vm.heap.generators.buffer_bytes();
        assert_eq!(after, before, "{source}");
    }
}

#[test]
fn every_way_to_take_the_values_gives_the_same() {
    check_all_ways(&[
        ("const g = function* () {}", ""),
        ("const g = function* () { yield 1; yield; return 3 }", "1|undefined"),
        (
            "const g = function* () { let a = 0, b = 1; while (a < 50) { yield a; [a, b] = [b, a + b] } }",
            "0|1|1|2|3|5|8|13|21|34",
        ),
        (
            "function* range(n) { for (let i = 0; i < n; i++) yield i }
             function* map(it, f) { for (const v of it) yield f(v) }
             function* filter(it, f) { for (const v of it) if (f(v)) yield v }
             const g = () => map(filter(range(10), (v) => v % 2), (v) => v * v)",
            "1|9|25|49|81",
        ),
        (
            "function* walk(t) { if (t) { yield* walk(t.l); yield t.v; yield* walk(t.r) } }
             const node = (v, l, r) => ({ v, l, r });
             const g = () => walk(node(4, node(2, node(1), node(3)), node(6, node(5), node(7))))",
            "1|2|3|4|5|6|7",
        ),
        (
            "const g = function* () { const r = yield* [1, 2]; yield r; yield* 'ab'; yield* new Set([3]);
                 yield* new Map([[4, 5]]); yield* []; yield* [, 6]; yield* [7].values() }",
            "1|2|undefined|a|b|3|4,5|undefined|6|7",
        ),
        (
            "function* inner() { yield 1; return 2 } const g = function* () { yield yield* inner() }",
            "1|2",
        ),
        (
            "const g = function* () { let n = 0; const bump = () => ++n;
                 yield* (function* () { yield bump(); yield bump() })(); yield n }",
            "1|2|2",
        ),
        (
            "const g = () => { const l = []; for (const f of (function* () { for (let i = 0; i < 3; i++) yield () => i })()) l.push(f);
                 return l.map((f) => f()).values() }",
            "0|1|2",
        ),
        (
            "const g = function* () { for (let i = 0; i < 2; i++) try { yield i } finally { yield 'f' } }",
            "0|f|1|f",
        ),
        (
            "class A { constructor() { this.k = 2 } *[Symbol.iterator]() { yield this.k; yield* this.more(1, 2) }
                 *more(a, b = a + 1, ...rest) { yield arguments.length; yield a + b + rest.length } }
             const g = () => new A()[Symbol.iterator]()",
            "2|2|3",
        ),
        (
            "const h = function* (a, ...rest) { yield a; yield arguments[2]; yield rest.length; yield typeof this; yield this === globalThis };
             const g = () => h(1, 2, 3)",
            "1|3|2|object|true",
        ),
    ]);
}

#[test]
fn errors_reach_whoever_waits_for_the_value() {
    check_all_ways(&[
        ("const g = function* () { yield 1; throw 'x' }", "threw x"),
        ("const g = function* () { null.x }", "threw TypeError"),
        (
            "function* inner() { yield 1; throw 'x' }
             const g = function* () { try { yield* inner() } catch (e) { yield 'caught ' + e } yield 2 }",
            "1|caught x|2",
        ),
        (
            "function* inner() { yield 1; throw 'x' } function* middle() { try { yield* inner() } finally { yield 'm' } }
             const g = function* () { yield* middle() }",
            "threw x",
        ),
        ("const g = function* () { yield* 5 }", "threw TypeError"),
        ("const g = function* () { try { yield* null } catch (e) { yield e.name } }", "TypeError"),
        (
            "const list = Object.defineProperty([1, 2, 3], 1, { get() { throw 'get' } });
             const g = function* () { try { yield* list } catch (e) { yield e } }",
            "1|get",
        ),
        (
            "let it; const h = function* () { try { it.next() } catch (e) { yield e.name } try { for (const v of it) {} } catch (e) { yield e.name }
                 try { [...it] } catch (e) { yield e.name } try { yield* it } catch (e) { yield e.name } }; const g = () => it = h()",
            "TypeError|TypeError|TypeError|TypeError",
        ),
    ]);
    check(&[
        (
            "const log = []; const make = () => { const it = (function* () { yield 1; throw 'boom' })();
                 it.return = () => { log.push('return'); return {} }; return it };
             try { for (const v of make()) log.push(v) } catch (e) { log.push(e) }
             try { const [a, b, c] = make() } catch (e) { log.push(e) }
             try { [...make()] } catch (e) { log.push(e) }
             for (const v of make()) { log.push(v); break }
             log.join()",
            "1,boom,boom,boom,1,return",
        ),
        (
            "const bad = (function* () { throw 'bad' })(), log = [];
             try { bad.next() } catch (e) { log.push(e) } log.push(bad.next().done, [...bad].length); log.join()",
            "bad,true,0",
        ),
    ]);
}

#[test]
fn next_return_and_throw_work_in_every_state() {
    const SHOW: &str = "const show = (f) => { try { const r = f(); return r.value + ':' + r.done } catch (e) { return 'threw ' + (e.name ?? e) } };";
    for (body, expected) in [
        (
            "const log = []; const it = (function* () { log.push(yield 1); log.push(yield 2); return 3 })();
             return [it.next('x'), it.next('y'), it.next('z'), it.next(), it.return(5), it.next()].map((r) => show(() => r)).concat(log).join()",
            "1:false,2:false,3:true,undefined:true,5:true,undefined:true,y,z",
        ),
        (
            "const g = function* () { try { yield 1 } catch (e) { yield 'c' + e } finally { yield 'f' } return 'r' }; const a = g(), b = g(), c = g(), d = g();
             return [show(() => a.throw(1)), show(() => a.next()), show(() => b.next()), show(() => b.throw(2)), show(() => b.next()), show(() => b.next()), show(() => b.next()),
                 show(() => c.next()), show(() => c.return(7)), show(() => c.next()), show(() => c.next()), show(() => d.return(8)), show(() => d.next())].join()",
            "threw 1,undefined:true,1:false,c2:false,f:false,r:true,undefined:true,\
             1:false,f:false,7:true,undefined:true,8:true,undefined:true",
        ),
        (
            "const log = [], inner = function* () { try { yield 1 } catch (e) { log.push('c' + e); yield 2 } finally { log.push('f') } };
             const outer = function* () { try { yield* inner() } finally { log.push('o') } }; const a = outer(), b = outer();
             log.push(a.next().value, a.throw('x').value, a.next().done); log.push(b.next().value, b.return(9).value, b.next().done); return log.join()",
            "cx,f,o,1,2,true,f,o,1,9,true",
        ),
        (
            "const inner = function* () { const got = yield 'a'; return 'r' + got }, it = (function* () { yield yield* inner() })();
             return [show(() => it.next(4)), show(() => it.next(5)), show(() => it.next())].join()",
            "a:false,r5:false,undefined:true",
        ),
        (
            "const it = (function* () { yield yield 1 })(); it.next(); return [show(() => it.next(...[5])), show(() => it.next.call(it))].join()",
            "5:false,undefined:true",
        ),
        (
            "const next = (function* () {})().next; return [show(() => next.call({})), show(() => next.call(undefined)), show(() => next.call([].values()))].join()",
            "threw TypeError,threw TypeError,threw TypeError",
        ),
        (
            "const next = (function* () {})().next, fresh = (async function* () {})(), ended = (async function* () {})(); ended.return();
             const all = [fresh, ended].flatMap((it) => { it.next = next; it[Symbol.iterator] = function () { return this };
                 return [show(() => next.call(it)), show(() => [...it]), show(() => Array.from(it)), show(() => { for (const v of it) return {} })] });
             return all.length + [...new Set(all)].join()",
            "8threw TypeError",
        ),
        (
            "const next = (function* () {})().next, all = [], ended = [];
             for (let i = 0; i < 30; i++) { const g = (function* () {})(); g.next(); ended.push(g);
                 const m = new Map; m.next = next; m[Symbol.iterator] = function () { return this };
                 all.push(show(() => [...m]), show(() => Array.from(m))) }
             return [...new Set(all)].join()",
            "threw TypeError",
        ),
        (
            "const r = (function* () { yield 1 })().next(); return JSON.stringify(r) + (Object.getPrototypeOf(r) === Object.prototype)",
            r#"{"value":1,"done":false}true"#,
        ),
        (
            "const it = (function* () { try { yield* [1, 2] } catch (e) { yield e.name } })(); const other = (function* () { yield* [1, 2] })(); other.next();
             return [show(() => it.next()), show(() => it.throw('x')), show(() => it.next()), show(() => other.return(4)), show(() => other.next())].join()",
            "1:false,TypeError:false,undefined:true,4:true,undefined:true",
        ),
        (
            "const log = [], proto = Object.getPrototypeOf([].values()), it = (function* () { yield* [1, 2, 3] })();
             proto.return = function (v) { log.push('r' + v + [...this].join()); return { value: 'own', done: true } };
             it.next(); log.push(it.return(4).value); delete proto.return; return log.join('|')",
            "r42,3|own",
        ),
    ] {
        let source = format!("(() => {{ {SHOW} {body} }})()");
        check(&[(&source, expected)]);
    }
}

#[test]
fn leaving_a_loop_early_closes_the_generator() {
    check(&[(
        "const log = []; function* g() { try { yield 1; yield 2 } finally { log.push('closed') } }
         for (const v of g()) { log.push(v); break }
         const [a] = g(); log.push(a);
         log.push((() => { for (const v of g()) return v })());
         try { for (const v of g()) throw 'x' } catch (e) { log.push(e) }
         outer: for (const i of [0]) for (const v of g()) continue outer;
         for (const v of g()) log.push(v);
         log.join()",
        "1,closed,closed,1,closed,1,closed,x,closed,1,2,closed",
    )]);
}

/// A result object of the page is read by `yield*` and again by whoever gets it, and all of
/// that can be seen. So these steps must be left to the general path as a whole.
#[test]
fn iterators_of_the_page_are_called_and_read_as_before() {
    const LOG: &str = "const log = [], result = (done, value) => ({ get done() { log.push('d'); return done }, get value() { log.push('v'); return value } });
        const inner = { [Symbol.iterator]() { log.push('i'); let k = 0; return { next(...a) { log.push('n' + a.join() + a.length); return result(k > 0, k++) } } } };
        function* g() { return yield* inner }";
    let expected = "i n1 d d v 0 n1 d v";
    check(&[
        (
            &format!("{LOG} for (const v of g()) log.push(v); log.join(' ')"),
            expected,
        ),
        (
            &format!("{LOG} log.push(...[...g()].map(() => 'e')); log.join(' ')"),
            "i n1 d d v n1 d v e",
        ),
        (
            &format!("{LOG} const it = g(); log.push(it.next(7).value, it.next(8).value); log.join(' ')"),
            "i n1 d v n81 d v 0 1",
        ),
        (
            "let outer; const inner = { [Symbol.iterator]() { return this }, next() {
                 try { outer.next() } catch (e) { return { value: e.name, done: false } } return { done: true } } };
             outer = (function* () { yield* inner })(); [outer.next().value, outer.next().value].join()",
            "TypeError,TypeError",
        ),
    ]);
}

#[test]
fn replaced_methods_are_called() {
    check(&[
        (
            "const proto = Object.getPrototypeOf(function* () {}).prototype, original = proto.next; function* g() { yield 1; yield 2 }
             const own = g(); own.next = function () { const r = original.call(this); if (!r.done) r.value *= 10; return r };
             const out = [[...own].join(), [...g()].join()];
             proto.next = function () { const r = original.call(this); if (!r.done) r.value += 5; return r };
             let sum = 0; for (const v of g()) sum += v; const [first] = g(); out.push([...g()].join(), sum, first, [...(function* () { yield* g() })()].join());
             proto.next = original; out.push([...g()].join()); out.join('|')",
            "10,20|1,2|6,7|13|6|11,12|1,2",
        ),
        (
            "function* g() { yield 1; yield 2; yield 3 } const it = g(); let sum = 0;
             for (const v of it) { it.next = () => { throw 1 }; sum += v } sum",
            "6",
        ),
        (
            "function* g() { yield 1 } const it = g(); it[Symbol.iterator] = () => [7].values(); let sum = 0; for (const v of it) sum += v;
             g.prototype.next = () => ({ done: true }); [sum, [...it].join(), [...g()].length].join()",
            "7,7,0",
        ),
        (
            "function* g() {} g.prototype = {}; const a = typeof g().next; g.prototype = null; const b = g();
             [a, typeof b.next, Object.getPrototypeOf(b) === Object.getPrototypeOf(g).prototype].join()",
            "undefined,function,true",
        ),
    ]);
}

#[test]
fn closures_share_variables_with_a_suspended_generator() {
    check(&[
        (
            "function* g() { let n = 0; const get = () => n, set = (v) => { n = v }; while (n < 100) { yield [get, set]; n++ } }
             const it = g(), [get, set] = it.next().value; set(5); const a = get(); it.next(); const b = get(); set(50); it.next(); [a, b, get()].join()",
            "5,6,51",
        ),
        (
            "function* g() { let x; const get = () => x; x = yield get; yield x; x = yield 0; yield get() }
             const it = g(), get = it.next().value; [it.next(1).value, get(), it.next().value, it.next(2).value, get()].join()",
            "1,1,0,2,2",
        ),
        (
            "let read; function* inner() { yield 1; yield 2 } function* outer() { let n = 0; read = () => n++; yield* inner(); yield n }
             const it = outer(); it.next(); read(); it.next(); read(); [it.next().value, read()].join()",
            "2,2",
        ),
    ]);
}

#[test]
fn suspended_generators_survive_collections_and_are_freed_later() {
    let mut engine = Engine::new().expect("engine");
    let setup = "function* g(o) { const get = () => o.v; yield get; const own = { v: o.v + 1 }; yield* [own, { v: 5 }]; yield own.v + get() }
        var it = g({ v: 1 }); it.next(); 0";
    engine.eval_script(setup).expect("setup");
    for (source, expected) in [
        ("it.next().value.v", "2"),
        ("it.next().value.v", "5"),
        ("it.next().value", "3"),
        ("it.next().done", "true"),
    ] {
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert_eq!(engine.eval_script(source).expect(source), expected);
    }
    let mut live = |source: &str| {
        engine.eval_script(source).expect(source);
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        assert_eq!(vm.heap.miscounted(), []);
        vm.heap.generators.live_len()
    };
    let before = live("0");
    let loops = "for (let i = 0; i < 50; i++) { const it = g({ v: i }); it.next(); if (i % 2) it.next() } 0";
    assert_eq!(live(loops), before);
}

#[test]
fn parameters_with_code_are_prepared_once() {
    let mut engine = Engine::new().expect("engine");
    let setup = "function* g(from = 0, to = from + 3, { step = 1 } = {}) { for (let i = from; i < to; i += step) yield i }
        function f(n) { let s = ''; for (let i = 0; i < n; i++) s = [...g(), ...g(5), ...g(1, 9, { step: 4 })].join(); return s }";
    engine.eval_script(setup).expect("setup");
    let mut chunks = |source: &str, expected: &str| {
        let before = engine.realm().vm.chunks.len();
        assert_eq!(engine.eval_script(source).expect(source), expected);
        engine.realm().vm.chunks.len() - before
    };
    let values = "0,1,2,5,6,7,1,5";
    chunks("f(1)", values);
    assert_eq!(chunks("f(5)", values), chunks("5", "5"));
}

#[test]
fn endless_generators_run_out_of_steps() {
    for source in [
        "for (const v of (function* () { while (true) yield 1 })()) {}",
        "[...(function* () { while (true) yield 1 })()]",
        "[...(function* () { yield* (function* () { while (true) yield 1 })() })()]",
    ] {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(10_000);
        let error = engine.eval_script(source).expect_err(source);
        assert!(error.message.contains("iteration loops"), "{error}");
        let vm = &mut engine.realm_mut().vm;
        assert_eq!((vm.frames.len(), vm.handle_stack.len()), (0, 0), "{source}");
        assert!(vm.parked_gen.is_none(), "{source}");
        vm.reset_fuel(u64::MAX);
        let again = engine.eval_script("[...(function* () { yield 1; yield 2 })()].join()");
        assert_eq!(again.expect("again"), "1,2");
    }
}

#[test]
fn async_code_uses_generators_as_before() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var out = []; function* g() { yield Promise.resolve(1); yield 2; return 3 }
        async function* h() { yield* g(); const r = yield* (async function* () { yield 4; return 5 })(); yield r }
        const tick = async (n) => { await null; return n * 2 }; function* ticks() { for (let i = 4; i < 7; i++) yield tick(i) }
        async function run() { for (const v of g()) out.push(await v); for await (const v of g()) out.push(v);
            for await (const v of h()) out.push(v); for (const p of ticks()) out.push(await p); try { for (const v of g()) { await null; throw 'x' } } catch (e) { out.push(e) } }
        run().then(() => out.push('end')); 0";
    engine.eval_script(setup).expect("setup");
    let result = engine.eval_script("out.join()").expect("result");
    assert_eq!(result, "1,2,1,2,1,2,4,5,8,10,12,x,end");
}

#[test]
fn compact_generator_data_edge_cases() {
    check(&[
        (
            r#"(() => { const log = []; function* inner() { try { yield 1; yield 2; } catch (e) { log.push('ic:' + e); yield 'caught'; } finally { log.push('if'); } } function* outer() { try { yield* inner(); } finally { log.push('of'); } } const a = outer(); log.push('a1:' + a.next().value); const r1 = a.return('R'); log.push('a2:' + r1.value + ':' + r1.done); log.push('a3:' + a.next().done); const b = outer(); log.push('b1:' + b.next().value); log.push('b2:' + b.throw('E').value); log.push('b3:' + b.next().done); return log.join('|'); })()"#,
            "a1:1|if|of|a2:R:true|a3:true|b1:1|ic:E|b2:caught|if|of|b3:true",
        ),
        (
            r#"(() => { let it; const errs = []; function* g() { for (const op of [() => it.next(), () => it.return(1), () => it.throw(1), () => { for (const v of it) errs.push(v); }]) { try { op(); errs.push('ok'); } catch (e) { errs.push(e.name); } } yield 'done'; } it = g(); errs.push(it.next().value, String(it.next().done)); return errs.join(','); })()"#,
            "TypeError,TypeError,TypeError,TypeError,done,true",
        ),
        (
            r#"(() => { const log = []; function* a() { log.push('bodyA'); yield 1; } function* b(x = (log.push('defB'), 7)) { log.push('bodyB:' + x); yield x; } const ga = a(); const ra = ga.return('earlyA'); const gb = b(); const rb = gb.return('earlyB'); return [ra.value, ra.done, ga.next().done, rb.value, rb.done, gb.next().done, log.join(',')].join('|'); })()"#,
            "earlyA|true|true|earlyB|true|true|defB",
        ),
    ]);
}

#[test]
fn compact_generator_gc_and_async_drain() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"var g1 = (function* (a, b = { v: a.v + 1 }) { yield a.v; yield b.v; })({ v: 10 }); var g2 = (function* () { let o = { v: 20 }; const get = () => o.v; yield get; yield* [{ v: 30 }]; yield get() + 1; })(); var out = [g1.next().value]; var getter = g2.next().value; 0"#;
    engine.eval_script(setup).expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(vm.heap.miscounted(), []);
    assert_eq!(
        engine
            .eval_script("[g1.next().value, g1.next().done, g2.next().value.v].join()")
            .expect("g1"),
        "11,true,30"
    );
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(vm.heap.miscounted(), []);
    assert_eq!(
        engine
            .eval_script("[g2.next().value, g2.next().done, getter()].join()")
            .expect("g2"),
        "21,true,20"
    );
    let setup = r#"var alog = []; async function* inner() { yield 1; yield 2; } async function* ag() { yield* inner(); yield 3; } var a = ag(); (async () => { for await (const v of a) alog.push('v' + v); const r1 = await a.next(); alog.push('n:' + r1.value + ':' + r1.done); const r2 = await a.return('R'); alog.push('r:' + r2.value + ':' + r2.done); try { await a.throw('E'); } catch (e) { alog.push('t:' + e); } const syncNext = (function* () {})().next; try { syncNext.call(a); } catch (e) { alog.push('s:' + e.name); } })(); 0"#;
    engine.eval_script(setup).expect("async setup");
    assert_eq!(
        engine.eval_script("alog.join('|')").expect("alog"),
        "v1|v2|v3|n:undefined:true|r:R:true|t:E|s:TypeError"
    );
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(vm.heap.miscounted(), []);
}

const YOUNG_HELPERS: &str = r#"
    var seq = 0; var junk = []; var result = '';
    const churn = () => {
        const kept = [];
        for (let i = 0; i < 24; i++) kept.push({ i }, [i], 'junk' + i, () => i, new Number(i), new Map([[i, i]]));
        junk = kept;
    };
"#;

fn eval_case(engine: &mut Engine, source: &str, label: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{label}: {error}: {source}"))
}

fn collect_full_now(engine: &mut Engine, label: &str) {
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(vm.heap.miscounted(), [], "{label}");
}

fn collect_young_now(engine: &mut Engine, label: &str) {
    let vm = &mut engine.realm_mut().vm;
    vm.collect_young(&mut DefaultHost);
    assert_eq!(vm.heap.miscounted(), [], "{label}");
}

fn drive_sync_young(engine: &mut Engine, label: &str, expected: &str) {
    assert_eq!(eval_case(engine, "it.next().value", label), "0");
    assert_eq!(eval_case(engine, "it.next().value", label), "0");
    assert_eq!(eval_case(engine, "it.next().value", label), "1");
    collect_full_now(engine, label);
    assert_eq!(eval_case(engine, "it.next().value", label), "1");
    collect_young_now(engine, label);
    assert_eq!(eval_case(engine, "churn(); 0", label), "0");
    collect_young_now(engine, label);
    assert_eq!(
        eval_case(
            engine,
            "[read(it.next().value), it.next().done].join()",
            label
        ),
        format!("{expected},true")
    );
    collect_full_now(engine, label);
}

fn drive_async_young(engine: &mut Engine, label: &str, expected: &str) {
    assert_eq!(eval_case(engine, "it.next(); 0", label), "0");
    collect_full_now(engine, label);
    assert_eq!(eval_case(engine, "p2 = it.next(); 0", label), "0");
    collect_young_now(engine, label);
    assert_eq!(eval_case(engine, "churn(); 0", label), "0");
    collect_young_now(engine, label);
    assert_eq!(eval_case(engine, "gateResolve(1); 0", label), "0");
    assert_eq!(
        eval_case(
            engine,
            "p2.then((r) => { result = read(r.value) + ':' + r.done }); 0",
            label
        ),
        "0"
    );
    assert_eq!(
        eval_case(engine, "result", label),
        format!("{expected}:false")
    );
    assert_eq!(
        eval_case(
            engine,
            "p3 = it.next(); p3.then((r) => { result = result + '|' + r.done }); 0",
            label
        ),
        "0"
    );
    assert_eq!(
        eval_case(engine, "result", label),
        format!("{expected}:false|true")
    );
    collect_full_now(engine, label);
}

fn run_young_yield_case(name: &str, make: &str, read: &str, mode: &str, expected: &str) {
    let mut engine = Engine::new().expect("engine");
    eval_case(&mut engine, YOUNG_HELPERS, name);
    let setup = if mode == "async" {
        format!(
            "const make = {make}; const read = {read};
             var gateResolve; const gate = new Promise((r) => {{ gateResolve = r; }});
             async function* g() {{ let keep = 1; yield 0; keep = make(); await gate; yield keep; }}
             var it = g(); var p2, p3; 0"
        )
    } else if mode == "captured" {
        format!(
            "const make = {make}; const read = {read};
             function* g(n) {{ let keep = 1; const get = () => keep; for (let i = 0; i < n; i++) {{ yield i; if (i === 1) keep = make(); yield i; }} yield get(); }}
             var it = g(2); 0"
        )
    } else {
        format!(
            "const make = {make}; const read = {read};
             function* g(n) {{ let keep = 1; for (let i = 0; i < n; i++) {{ yield i; if (i === 1) keep = make(); yield i; }} yield keep; }}
             var it = g(2); 0"
        )
    };
    eval_case(&mut engine, &setup, &format!("{name} {mode}"));
    let label = format!("{name} {mode}");
    if mode == "async" {
        drive_async_young(&mut engine, &label, expected);
    } else {
        drive_sync_young(&mut engine, &label, expected);
    }
}

#[test]
fn young_collections_after_generator_yield() {
    let kinds = [
        ("object", "() => ({ n: 7 })", "(v) => v.n", "7"),
        ("array", "() => [7]", "(v) => v[0]", "7"),
        ("string", "() => 'v' + (++seq)", "(v) => v", "v1"),
        ("closure", "() => (() => 7)", "(f) => f()", "7"),
        (
            "boxed number",
            "() => new Number(7)",
            "(n) => n.valueOf()",
            "7",
        ),
    ];
    for (name, make, read, expected) in kinds {
        for mode in ["plain", "captured", "async"] {
            run_young_yield_case(name, make, read, mode, expected);
        }
    }
}

fn register_native(engine: &mut Engine, name: &str, function: crate::vm::NativeFnPtr) {
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern(name);
    let value = vm.register_native(atom, function);
    vm.declare_global(atom, value, true);
}

macro_rules! gc_native {
    ($name:ident, $method:ident) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            _: Value,
            _: &[Value],
        ) -> Result<Value, JsError> {
            vm.$method(host);
            assert_eq!(vm.heap.miscounted(), []);
            Ok(Value::UNDEFINED)
        }
    };
}
gc_native!(full_gc, collect_garbage);
gc_native!(young_gc, collect_young);

struct LostStore;

impl CodeStore for LostStore {
    fn min_bytes(&self) -> usize {
        0
    }

    fn put(&self, _: &[u8]) -> Option<u32> {
        Some(1)
    }

    fn read(&self, _: u32, _: usize, _: usize, _: &mut Vec<u8>) -> bool {
        false
    }

    fn release(&self, _: u32, _: usize) {}
}

fn evict_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let closure = args[0].as_object().expect("closure");
    let chunk = crate::vm::upvalue::closure_chunk(vm.heap.header(closure)).expect("chunk");
    let evicted = evict_chunk(&mut vm.chunks, &vm.frames, chunk, &LostStore)?;
    assert!(evicted);
    Ok(Value::UNDEFINED)
}

#[test]
fn parked_for_of_generator_with_callbacks_spills_and_reentry() {
    check(&[
        (
            "(() => { function* g(n) { for (let i = 0; i < n; i++) yield i; } const small = (x) => x * 2; const deep = (k) => (k <= 0 ? 1 : 1 + deep(k - 1)); let s1 = 0, s2 = 0; for (const v of g(10)) s1 += small(v); for (const v of g(6)) s2 += v + (v === 3 ? deep(20) : 0); return s1 + '|' + s2; })()",
            "90|36",
        ),
        (
            "(() => { const log = []; function* range(n) { try { for (let i = 0; i < n; i++) yield i; } finally { log.push('r'); } } function* evens(it) { try { for (const v of it) if (v % 2 === 0) yield v; } finally { log.push('e'); } } const out = []; for (const v of evens(range(10))) { out.push(v); if (v === 4) break; } const g = range(5); g.return = undefined; const part = []; const take2 = (it) => { for (const v of it) { part.push(v); if (v === 1) return; } }; take2(g); part.push(g.next().value); return [out.join(','), part.join(','), log.join(',')].join('|'); })()",
            "0,2,4|0,1,2|r,e",
        ),
        (
            "(() => { function* g(n) { try { for (let i = 0; i < n; i++) yield i; } catch (e) { yield 'c:' + e; } } const it1 = g(6), a = []; for (const v of it1) { a.push(v); if (v === 1) a.push('n:' + it1.next().value); } const it2 = g(6), b = []; for (const v of it2) { b.push(v); if (v === 1) b.push('t:' + it2.throw('x').value); } const it3 = g(6), c = []; const step = (it) => { for (const v of it) { c.push('s:' + v); break; } }; it3.return = undefined; for (const v of it3) { c.push(v); if (v === 1) step(it3); } return [a.join(','), b.join(','), c.join(',')].join('|'); })()",
            "0,1,n:2,3,4,5|0,1,t:c:x|0,1,s:2,3,4,5",
        ),
    ]);
}

#[test]
fn parked_for_of_generator_survives_young_and_full_gc() {
    let mut engine = Engine::new().expect("engine");
    register_native(&mut engine, "gcFull", full_gc);
    register_native(&mut engine, "gcYoung", young_gc);
    let source = r#"
        var seq = 0, out = [], step = 0, junk = [];
        const churn = () => { const kept = []; for (let i = 0; i < 24; i++) kept.push({ i }, 'junk' + i, () => i); junk = kept; };
        function* g() {
            yield 0; yield 0;
            const o = { k: 7 }, s = 's' + (++seq), f = () => 9;
            yield 1; yield 1; yield 2; yield 2; yield 3; yield 3;
            out.push([o.k, s, f()].join(':'));
        }
        for (const v of g()) {
            out.push(v); step++;
            if (step === 2) gcFull();
            if (step === 3) { gcYoung(); churn(); gcYoung(); }
        }
        out.join(',');
    "#;
    assert_eq!(
        engine.eval_script(source).expect(source),
        "0,0,1,1,2,2,3,3,7:s1:9"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn parked_for_of_generator_handles_chunk_eviction() {
    let mut engine = Engine::new().expect("engine");
    register_native(&mut engine, "evict", evict_native);
    let source =
        "function* g() { yield 1; yield 2; } for (const v of g()) { if (v === 1) evict(g); }";
    let error = engine.eval_script(source).expect_err("evicted");
    assert_eq!(error.message, "chunk is not resident");
    let vm = &engine.realm().vm;
    assert!(vm.frames.is_empty());
    assert!(vm.parked_gen.is_none());
}

fn check_clean(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let mut engine = Engine::new().expect("engine");
        let actual = engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, *expected, "{source}");
        assert!(engine.realm().vm.parked_gen.is_none(), "{source}");
    }
}

fn check_async_clean(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let mut engine = Engine::new().expect("engine");
        assert_eq!(engine.eval_script(source).expect(source), "0");
        let actual = engine.eval_script("out.join(',')").expect(source);
        assert_eq!(actual, *expected, "{source}");
        assert!(engine.realm().vm.parked_gen.is_none(), "{source}");
    }
}

#[test]
fn parked_generator_unwinds_suspends_and_aborts() {
    check_clean(&[
        (
            r#"var it, log = []; function* g() { try { yield 1; yield 2; } finally { log.push('f'); } }
            function outer(cb) { const keep = { a: 7 }; it = g(); try { for (const v of it) cb(v); }
            catch (e) { log.push('c:' + e + ':' + keep.a); } const r = it.next(); return [log.join(','), r.value, r.done, keep.a].join('|'); }
            outer((v) => { if (v === 1) throw 'boom'; });"#,
            "f,c:boom:7||true|7",
        ),
        (
            r#"var it, log = []; function* g() { try { yield 1; yield 2; yield 3; } finally { log.push('f'); } }
            function outer() { const keep = { a: 7 }; it = g(); it.return = undefined;
            try { for (const v of it) { log.push(v); if (v === 1) throw 'boom'; } }
            catch (e) { log.push('c:' + e + ':' + keep.a); } const r = it.next(); return [log.join(','), r.value, r.done, keep.a].join('|'); }
            outer();"#,
            "1,c:boom:7|2|false|7",
        ),
    ]);
    check_async_clean(&[
        (
            r#"var out = []; async function run(name) { function* g() { for (let i = 0; i < 3; i++) yield i; }
            for (const v of g()) { out.push(name + v); await null; } out.push(name + 'done'); }
            Promise.all([run('a'), run('b')]).then(() => out.push('all')); 0"#,
            "a0,b0,a1,b1,a2,b2,adone,bdone,all",
        ),
        (
            r#"var out = []; async function* ag(name) { function* g() { yield 1; yield 2; }
            for (const v of g()) { out.push(name + v); yield v; } }
            const ax = ag('x'), ay = ag('y'); (async () => {
            out.push((await ax.next()).value); out.push((await ay.next()).value);
            out.push((await ax.next()).value); out.push((await ay.next()).value);
            out.push((await ax.next()).done); out.push((await ay.next()).done); out.push('done'); })(); 0"#,
            "x1,1,y1,1,x2,2,y2,2,true,true,done",
        ),
    ]);
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("for (const v of (function* () { yield 1; yield 2 })()) throw 'stop'")
        .expect_err("abort");
    let vm = &mut engine.realm_mut().vm;
    assert!(vm.frames.is_empty() && vm.parked_gen.is_none());
    assert_eq!(engine.eval_script("1 + 2").expect("recovers"), "3");
}

#[test]
fn yield_star_results_stay_unchanged() {
    check(&[
        (
            "function* g() { yield* [1, 2]; yield* 'ab'; const r = yield* (function* () { yield 3; return 9 })(); yield r; return r + 1 }
             const it = g(), out = []; let step; while (!(step = it.next()).done) out.push(step.value); out.push(step.value); out.join()",
            "1,2,a,b,3,9,10",
        ),
        (
            "function* g() { yield* [1, 2]; yield* (function* () { yield 3; return 4 })(); yield* 'ab' } [...g()].join()",
            "1,2,3,a,b",
        ),
    ]);
}

#[test]
fn a_failed_spread_leaves_no_handles() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var a = [1, 2, 3]; Object.defineProperty(a, '2', { get() { throw new RangeError('stop') } });
             function* g() { yield* a } 0",
        )
        .expect("setup");
    let error = engine.eval_script("[...g()]").expect_err("spread");
    assert_eq!(error.message, "stop");
    assert_eq!(engine.realm().vm.handle_stack.len(), 0);
}
