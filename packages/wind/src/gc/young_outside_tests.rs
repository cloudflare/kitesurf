// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Old objects that get young values in properties outside their cell. Those lie in a buffer that
//! the collector only reads with its owner, so every way to write one has to report the owner.

use alloc::format;
use alloc::string::ToString;

use super::young_tests::{ZEAL, engine, run};
use crate::counters::{Event, total};

/// `big` fills its cell and a buffer for four values, so that one more property needs a larger
/// buffer. `holding` returns such an object that has `v` in the buffer.
const HELPERS: &str = "
    const big = () => ({ p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8, p9: 9,
                         p10: 10, p11: 11 });
    const holding = (v) => { const o = big(); o.p9 = v; return o };
    const nine = (use) => { for (let i = 0; i < 9; i++) use(i) };
    class Same { constructor(o) { return o } }
    var cases = []; 0";

/// A case makes an object, gives it something young, and reads that back. All objects are old by
/// the time of the writes, and the same collections serve all cases.
fn assert_kept(cases: &[(&str, &str, &str)]) {
    for source in ["make()", "link()"] {
        let mut engine = engine();
        run(&mut engine, HELPERS);
        for (setup, write, value) in cases {
            let write = write.replace('$', source);
            let case = format!("{{ {setup}; cases.push([() => {{ {write} }}, () => {value}]) }} 0");
            run(&mut engine, &case);
        }
        let finish = "full(); for (const [write] of cases) write(); \
             for (let i = 0; i < 2; i++) { young(); churn() } \
             cases.map(([, value]) => read(value())).join('')";
        assert_eq!(
            run(&mut engine, finish),
            "7".repeat(cases.len()),
            "{source}"
        );
    }
}

#[test]
fn old_objects_keep_young_values_that_overwrite_others() {
    let set = "const set = (o, v) => { o.p9 = v }, o = big()";
    assert_kept(&[
        ("const o = big()", "o.p9 = $", "o.p9"),
        (
            &format!("{set}; nine((i) => set(big(), i))"),
            "set(o, $)",
            "o.p9",
        ),
        (
            &format!(
                "{set}; nine((i) => {{ set(big(), i); set(Object.assign({{ x: 1 }}, big()), i) }})"
            ),
            "set(o, $)",
            "o.p9",
        ),
        (
            &format!("{set}; nine((i) => set(Object.assign({{ ['k' + i]: 1 }}, big()), i))"),
            "set(o, $)",
            "o.p9",
        ),
        ("const o = big()", "o['p' + 9] = $", "o.p9"),
        ("const o = big()", "Reflect.set(o, 'p9', $)", "o.p9"),
        ("const o = big()", "Object.assign(o, { p9: $ })", "o.p9"),
        ("const o = big()", "Object.assign(o, holding($))", "o.p9"),
        (
            "const o = big()",
            "Object.defineProperty(o, 'p9', { value: $ })",
            "o.p9",
        ),
        (
            "const o = big(), child = Object.create(o); child.p9",
            "o.p9 = $",
            "child.p9",
        ),
        ("const o = Object.assign([], big())", "o.p9 = $", "o.p9"),
        (
            "const o = Object.assign(() => 1, big())",
            "o.p9 = $",
            "o.p9",
        ),
        ("const o = big()", "delete o.p3; o.p9 = $", "o.p9"),
        ("const o = big()", "o.p9 = $; delete o.p3", "o.p9"),
        (
            "const o = big(), p = new Proxy(o, { set(t, k, v) { t[k] = v; return true } })",
            "p.p9 = $",
            "o.p9",
        ),
    ]);
}

#[test]
fn old_objects_keep_young_values_when_they_get_more_room() {
    let add = "const add = (o, v) => { o.q = v }, o = big()";
    assert_kept(&[
        ("const o = big()", "o.q = $", "o.q"),
        (&format!("{add}; nine((i) => add(big(), i))"), "add(o, $)", "o.q"),
        (
            &format!("{add}; nine((i) => {{ add(big(), i); add(Object.assign({{ x: 1 }}, big()), i) }})"),
            "add(o, $)",
            "o.q",
        ),
        (
            "const add = (o, v) => { o.q = v }, less = () => { const o = big(); delete o.p11; return o },
                 o = less(); nine((i) => add(less(), i))",
            "add(o, $)",
            "o.q",
        ),
        ("const o = big()", "o['p' + 12] = $", "o.p12"),
        ("const o = big()", "Object.assign(o, { q: $ })", "o.q"),
        ("const o = {}", "Object.assign(o, holding($))", "o.p9"),
        ("const o = big()", "Object.defineProperty(o, 'q', { value: $ })", "o.q"),
        ("const o = big()", "o.p9 = $; o.q = 1; o.r = 2", "o.p9"),
        ("const o = big()", "o.q = 1; young(); o.p9 = $", "o.p9"),
        (
            "let create = () => 0; const o = big();
             class Add extends Same { q = create() } nine(() => new Add(big()))",
            "create = () => $; new Add(o)",
            "o.q",
        ),
        (
            "let create = () => 0; const o = big();
             class Add extends Same { #q = create(); static get(o) { return o.#q } }
             nine(() => new Add(big()))",
            "create = () => $; new Add(o)",
            "Add.get(o)",
        ),
        (
            "const o = big(); class Add extends Same { #q = 0; static get(o) { return o.#q }
                 static set(o, v) { o.#q = v } }
             new Add(o); nine((i) => { const other = big(); new Add(other); Add.set(other, i) })",
            "Add.set(o, $)",
            "Add.get(o)",
        ),
    ]);
}

/// The object literal is there before what follows the dots is evaluated. So it can be old by
/// the time of the copy, although no other code has seen it yet.
#[test]
fn copies_that_became_old_before_they_were_filled_keep_young_values() {
    for literal in [
        "{ ...(full(), holding($)) }",
        "{ x: 1, ...(full(), holding($)) }",
    ] {
        assert_kept(&[("let copy", &format!("copy = {literal}"), "copy.p9")]);
    }
}

#[test]
fn random_growth_matches_a_model_across_both_kinds_of_collection() {
    let steps = if ZEAL { 60 } else { 2000 };
    let source = "{
        let seed = 11;
        const random = (n) =>
            (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0, (seed >>> 8) % n);
        const write = Array.from({ length: 40 }, (_, i) => eval('(o, v) => { o.p' + i + ' = v }'));
        const objects = [], expected = [], bad = [];
        for (let i = 0; i < 12; i++) { objects.push(i % 3 ? {} : Object.create(null)); expected.push([]) }
        for (let step = 0; step < STEPS; step++) {
            const at = random(12), o = objects[at], ids = expected[at];
            if (ids.length > 0 && random(15) === 0) { ids.pop(); delete o['p' + ids.length] }
            else {
                const next = random(3) ? Math.min(ids.length, 39) : random(ids.length || 1);
                write[next](o, { id: step }); ids[next] = step;
            }
            if (random(60) === 0) objects[at] = { ...o };
            if (random(4) === 0) young(); else if (random(25) === 0) full();
            const probe = random(12), found = Object.values(objects[probe]).map((v) => v.id);
            if (found.join() !== expected[probe].join()) bad.push(step);
        }
        bad.join()
    }";
    let source = source.replace("STEPS", &steps.to_string());
    let mut engine = engine();
    assert_eq!(run(&mut engine, &source), "");
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn writes_outside_the_cell_of_old_objects_do_not_leave_the_loop() {
    let mut engine = engine();
    run(&mut engine, HELPERS);
    run(
        &mut engine,
        "var o = big(), mixed = [big(), Object.assign({ x: 0 }, big())], list = [];
         function set(n) { for (let i = 0; i < n; i++) o.p11 = i }
         function setMixed(n) { for (let i = 0; i < n; i++) mixed[i & 1].p10 = i }
         function fill(n) { list = []; for (let i = 0; i < n; i++) list.push(big()) }
         function grow() { for (let i = 0; i < list.length; i++) { list[i].q = i; list[i].r = i } }
         set(9); setMixed(9); fill(9); grow(); fill(9); full(); 0",
    );
    let before = total(Event::WriteMiss);
    let steps = "set(9); setMixed(9); grow(); full(); set(9); setMixed(9); \
         list.every((o, i) => o.q === i && o.r === i && o.p11 === 11)";
    assert_eq!(run(&mut engine, steps), "true");
    assert_eq!(total(Event::WriteMiss), before);
}
