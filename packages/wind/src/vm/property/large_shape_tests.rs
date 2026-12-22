// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Objects with more properties than a computed key may give a shape.

use crate::counters::{Event, total};

/// Declares `names` and `object`, which has them all as properties written in the source.
fn setup(count: usize) -> String {
    let writes: String = (0..count).map(|i| format!("this.p{i} = {i};")).collect();
    format!(
        "const names = Array.from({{ length: {count} }}, (_, i) => 'p' + i);
         class Big {{ constructor() {{ {writes} }} }}
         let object = new Big();"
    )
}

#[test]
fn objects_with_many_named_properties_keep_their_behavior() {
    for count in [63, 64, 65, 200, 512, 513] {
        let source = format!(
            "{}
             const sum = (o) => names.reduce((all, name) => all + o[name], 0);
             const inOrder = (o) => Object.keys(o).join() === names.join();
             const expected = names.length * (names.length - 1) / 2;
             const out = [sum(object) === expected, inOrder(object), 'p9' in object];
             out.push(sum({{ ...object }}) === expected, inOrder(new Big()));
             object.p9 = 0; object.p62 += 1;
             out.push(sum(object) === expected - 8, sum(new Big()) === expected);
             object['computed'] = 1; object.late = 2;
             out.push(object.computed + object.late === 3, object.p62 === 63);
             delete object.p3;
             out.push(!('p3' in object), Object.keys(object).length === names.length + 1);
             const frozen = Object.freeze(new Big());
             frozen.p1 = 5; frozen.more = 1;
             out.push(frozen.p1 === 1, frozen.more === undefined);
             const hidden = Object.defineProperty(new Big(), 'p5', {{ enumerable: false }});
             out.push(Object.keys(hidden).length === names.length - 1, hidden.p5 === 5);
             out.every(Boolean) ? 'ok' : out.join()",
            setup(count)
        );
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, "ok", "{count} properties");
    }
}

#[test]
fn named_properties_past_the_limit_of_computed_keys_stay_cached() {
    let mut engine = crate::Engine::new().expect("engine");
    let source = format!(
        "{} function step(o) {{ o.p150 = o.p199 + o.p1 }} for (let i = 0; i < 5; i++) step(object)",
        setup(200)
    );
    engine.eval_script(&source).expect("setup");
    let before = total(Event::ReadMiss) + total(Event::WriteMiss);
    engine
        .eval_script("for (let i = 0; i < 1000; i++) step(object)")
        .expect("steps");
    let misses = total(Event::ReadMiss) + total(Event::WriteMiss) - before;
    assert!(misses < 10, "{misses} misses");
}

#[test]
fn computed_keys_still_move_to_a_dictionary() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "const make = (tag) => { const o = {}; \
        for (let i = 0; i < 300; i++) o[tag + i] = i; return o }; make('warm')",
        )
        .expect("setup");
    let before = engine.realm().vm.heap.shapes.len();
    engine
        .eval_script("for (let i = 0; i < 10; i++) make('key' + i + '_')")
        .expect("objects");
    let created = engine.realm().vm.heap.shapes.len() - before;
    assert!(created <= 10 * 64 + 10, "{created} shapes");
}

#[test]
fn maps_leave_few_shapes_and_records_share_theirs() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "const fill = (names) => { const o = {}; for (const name of names) o[name] = name; return o }; \
             const names = (tag, count) => Array.from({ length: count }, (_, i) => tag + i); \
             const record = names('field', 14); fill(record); fill(names('warm', 40)); 0",
        )
        .expect("setup");
    let mut created = |source: &str| {
        let before = engine.realm().vm.heap.shapes.len();
        assert_eq!(
            engine.eval_script(source).expect(source),
            "true",
            "{source}"
        );
        engine.realm().vm.heap.shapes.len() - before
    };
    let map = "(() => { const all = names('key', 40), o = fill(all); all.push('late', 'key1'); \
        o.late = 1; o['key' + 1] = 2; delete o.key0; o.key0 = 3; \
        return Object.keys(o).join() === [...all.slice(1, 41), 'key0'].join() \
            && o.key1 === 2 && o.key39 === 'key39' && o.key0 === 3 })()";
    assert!(created(map) <= 20);
    let records = "(() => { let sum = 0; for (let i = 0; i < 10; i++) { const o = fill(record); \
        o.field3 = i; sum += o.field3 } return sum === 45 })()";
    assert!(created(records) <= 2);
}
