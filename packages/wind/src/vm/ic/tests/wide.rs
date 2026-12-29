use crate::counters::{Event, total};
fn misses(engine: &mut Engine, call: &str) -> (u32, u32) {
    let before = [Event::ReadMiss, Event::WriteMiss].map(total);
    run(engine, call);
    let after = [Event::ReadMiss, Event::WriteMiss].map(total);
    (after[0] - before[0], after[1] - before[1])
}

const DICTIONARY: &str = "var d = {}; for (let i = 0; i < 20; i++) d['k' + i] = i; d.a = 1;";

/// A dictionary reads and writes at a cached site, including an inherited name.
#[test]
fn dictionaries_read_and_write_on_the_fast_path() {
    let setup =
        format!("{DICTIONARY} var proto = {{ inherited: 2 }}; Object.setPrototypeOf(d, proto);");
    assert_fast(&setup, "d.a = d.a + 1; d.a; d.missing; d.k19; d.inherited");
    let got = crate::eval_fresh(
        "(() => { const d = {}; for (let i = 0; i < 20; i++) d['k' + i] = i; d.a = 1; \
         const read = (o) => [o.a, o.missing, o.k19].join(); \
         const out = [read(d)]; for (let i = 0; i < 3; i++) { d.a += 1; out.push(read(d)) } \
         delete d.a; out.push(read(d)); d.a = 5; out.push(read(d)); return out.join('|') })()",
    )
    .expect("eval");
    assert_eq!(got, "1,,19|2,,19|3,,19|4,,19|,,19|5,,19");
}

/// A frozen or read-only dictionary write still misses and keeps the old value.
#[test]
fn frozen_and_read_only_dictionaries_keep_their_value() {
    for freeze in [
        "Object.freeze(d)",
        "Object.defineProperty(d, 'a', { writable: false })",
    ] {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            &format!(
                "{DICTIONARY} function spin(n) {{ for (let i = 0; i < n; i++) {{ \
                 d.a = d.a + 1; d.a }} }} spin(3); {freeze}"
            ),
        );
        let (reads, writes) = misses(&mut engine, "spin(10)");
        assert_eq!(reads, 0, "{freeze}");
        assert!(writes > 0, "{freeze}");
        assert_eq!(run(&mut engine, "d.a"), "4", "{freeze}");
    }
}

/// An accessor in a dictionary still runs through the general path.
#[test]
fn dictionary_accessors_still_run() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            "{DICTIONARY} var seen = 0; function spin(n) {{ for (let i = 0; i < n; i++) {{ \
             d.a = d.a + 1; d.a }} }} spin(3); Object.defineProperty(d, 'a', \
             {{ get() {{ return 42 }}, set(v) {{ seen = v }} }})"
        ),
    );
    let (reads, _) = misses(&mut engine, "spin(10)");
    assert!(reads > 0, "accessor read missed before");
    assert_eq!(run(&mut engine, "[d.a, seen].join()"), "42,43");
}

/// A deleted dictionary property answers through the prototype and can be added back.
#[test]
fn deleted_dictionary_properties_come_back() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            "{DICTIONARY} function setA(v, n) {{ for (let i = 0; i < n; i++) d.a = v }} \
             setA(1, 3);"
        ),
    );
    run(&mut engine, "delete d.a");
    assert_eq!(run(&mut engine, "String(d.a)"), "undefined");
    let (reads, writes) = misses(&mut engine, "setA(5, 10)");
    assert_eq!(reads, 0);
    assert!(writes > 0);
    assert_eq!(run(&mut engine, "d.a"), "5");
    let (reads, writes) = misses(&mut engine, "setA(6, 10)");
    assert_eq!((reads, writes), (0, 0));
    assert_eq!(run(&mut engine, "d.a"), "6");
}

/// A prototype changed after caching answers from the new chain, and a proxy keeps its trap.
#[test]
fn dictionary_prototypes_are_asked_again() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            "{DICTIONARY} var proto = {{ x: 9 }}; function read() {{ return d.x }} \
             for (let i = 0; i < 3; i++) read()"
        ),
    );
    assert_eq!(run(&mut engine, "String(read())"), "undefined");
    run(&mut engine, "Object.setPrototypeOf(d, proto)");
    assert_eq!(run(&mut engine, "read()"), "9");
    run(&mut engine, "proto.x = 10");
    assert_eq!(run(&mut engine, "read()"), "10");
    run(&mut engine, "Object.setPrototypeOf(d, { x: 11 })");
    assert_eq!(run(&mut engine, "read()"), "11");
    run(
        &mut engine,
        "Object.setPrototypeOf(d, new Proxy({}, { get(t, k) { return k === 'x' ? 7 : undefined } })); 0",
    );
    let (reads, _) = misses(&mut engine, "for (let i = 0; i < 10; i++) read(); 0");
    assert!(reads > 0);
    assert_eq!(run(&mut engine, "read()"), "7");
}

/// A literal that follows many other literal properties in one chunk still keeps a shape.
#[test]
fn a_large_literal_after_many_others_keeps_a_shape() {
    let pad = list(0..300, |i| format!("a{i}: 0"), ", ");
    let keys = list(0..100, |i| format!("k{i}: {i}"), ", ");
    let setup = format!("var pad = {{ {pad} }}; var big = {{ {keys} }};");
    assert_fast(&setup, "big.k0; big.k50; big.k99");
}

