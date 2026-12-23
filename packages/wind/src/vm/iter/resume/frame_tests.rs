// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frames of generators among those of other functions. Registers above the running function
//! hold leftovers, so each case also runs with collections between and within its steps.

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
