// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

use super::{Flags, engine};
use crate::Engine;
use crate::realm::Realm;
use crate::vm::FUEL_EXHAUSTED_MESSAGE;

const FUEL: u64 = 100_000;

/// Every way for a script to run a pattern. The last three need the global flag, which all the
/// patterns here have.
const WAYS: [&str; 8] = [
    "r.exec(s)",
    "r.test(s)",
    "s.match(r)",
    "s.search(r)",
    "s.replace(r,'')",
    "s.split(r)",
    "[...s.matchAll(r)]",
    "s.replaceAll(r,'')",
];

/// Patterns that take exponential time on `s`. The second one is only tried at the start of it,
/// and the third one runs in the engine for duplicate group names.
const ENDLESS: [&str; 3] = ["(?:a|a)*$", "^(?:a|a)*$", "^(?:(?<x>a)|(?<x>a))*\\\\k<x>$"];

fn stops(engine: &mut Engine, script: &str) {
    engine.realm_mut().vm.reset_fuel(FUEL);
    let error = engine.eval_script(script).expect_err(script);
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE, "{script}");
    assert_eq!(engine.realm().vm.fuel, 0, "{script}");
}

#[test]
fn every_way_to_run_a_pattern_stops_when_the_fuel_is_spent() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var s='a'.repeat(80)+'!',r;")
        .expect("setup");
    // An own `exec` sends the operation down the generic path.
    for prepare in ["", "r.exec=r.exec;"] {
        for pattern in ENDLESS {
            for way in WAYS {
                stops(
                    &mut engine,
                    &format!("r=new RegExp('{pattern}','g');{prepare}{way}"),
                );
                stops(
                    &mut engine,
                    &format!("r=new RegExp('{pattern}','gy');{prepare}{way}"),
                );
            }
        }
    }
    engine.realm_mut().vm.reset_fuel(FUEL);
    let after = engine.eval_script("/a+!/.test(s)").expect("fresh fuel");
    assert_eq!(after, "true");
}

/// A search that passes over text without trying to match still has to pay for it, or a page could
/// repeat it on a long text for free.
#[test]
fn fast_searches_are_charged() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var s='a'.repeat(80000),wide=s+'\\u03c0';")
        .expect("setup");
    for pattern in [
        "b",
        "[bcd]",
        "[b-z]",
        "bcd",
        "\\s+$",
        "^.*b",
        "^.*?b",
        "^[^b]*b",
        "^a+:",
        "^a+?:",
        "^(?:a|b)*c",
        "^(?:ab?)*?c",
        "(?:b|c)d",
        ".b",
        "(^|[^\\\\:])\\/\\/.*",
        "[a-z][A-Z]|[A-Z]{2}[a-z]|[0-9][a-zA-Z]|[a-zA-Z][0-9]|[^a-zA-Z0-9 ]",
        "\\u00a0",
    ] {
        for text in ["s", "wide"] {
            engine.realm_mut().vm.reset_fuel(2_000);
            let script = format!("/{pattern}/.test({text})");
            let error = engine.eval_script(&script).expect_err(&script);
            assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE, "{script}");
        }
    }
}

#[test]
fn a_failed_operation_leaves_last_index_and_statics_alone() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var s='a'.repeat(80)+'!',r=/^(?:a|a)*$/y;/(k)ept/.exec('kept');")
        .expect("setup");
    stops(&mut engine, "r.test(s)");
    engine.realm_mut().vm.reset_fuel(FUEL);
    let state = engine.eval_script("r.lastIndex+RegExp.$1+RegExp.lastMatch");
    assert_eq!(state.expect("state"), "0kkept");
}

#[test]
fn a_global_loop_spends_what_its_matches_spend() {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    for (pattern, text) in [
        ("a+b", "aab xaab aaac aab"),
        ("[a-c]*?b", "\u{e9}aab xaab aaac aab"),
        ("(?:a|b)+", "\u{3c0}aab xaab aaac aab"),
        ("(?:(?<x>a)|(?<x>b))\\k<x>", "aab xbbb aaac ab"),
    ] {
        let source = vm.heap.strings.intern_str(pattern);
        let input = vm.heap.strings.intern_str(text);
        let compiled = engine::compile(vm, source, Flags(Flags::GLOBAL)).expect(pattern);
        vm.reset_fuel(FUEL);
        let found = compiled.exec_all_fuel(vm, input).expect("loop");
        let together = FUEL - vm.fuel;
        assert!(together > 0 && found.len() > 1, "/{pattern}/");
        vm.reset_fuel(FUEL);
        let mut from = 0;
        for expected in &found {
            let matched = compiled.exec_heap_fuel(vm, input, from).expect("match");
            assert_eq!(matched.as_ref(), Some(expected), "/{pattern}/");
            from = expected.range.end;
        }
        let last = compiled.exec_heap_fuel(vm, input, from).expect("miss");
        assert_eq!(last, None, "/{pattern}/");
        assert_eq!(FUEL - vm.fuel, together, "/{pattern}/");
    }
}

#[test]
fn backtracking_stack_handles_ordinary_and_short_matches() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var ok='ab'.repeat(500000);")
        .expect("setup");
    // Ordinary long matches stay within the backtrack stack under default u64::MAX fuel.
    assert_eq!(
        engine
            .eval_script("/^(?:a|b)*$/.test(ok)")
            .expect("1M match"),
        "true"
    );
    assert_eq!(
        engine
            .eval_script("/(a)+b/.test('a'.repeat(20000)+'b')")
            .expect("20k capture loop"),
        "true"
    );
    // The capture-heavy pattern still answers correctly on a short input.
    assert_eq!(
        engine
            .eval_script("/(?:(a)()()()()())+b/.test('aaab')")
            .expect("short capture loop"),
        "true"
    );
}
