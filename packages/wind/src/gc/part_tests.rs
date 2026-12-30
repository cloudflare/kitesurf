// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Large containers, of which a young collection only reads the parts that were written to. The
//! checks in `check` read all others. The gc_zeal build would take minutes to fill them.

use alloc::format;

use super::young_tests::{engine, run};

/// Fills the container of `setup`, makes it old, and stores a young value for each `$` in
/// `write`. All values that `values` lists have to be there after that, and after a second time.
fn assert_kept(setup: &str, write: &str, values: &str) {
    for source in ["make()", "link()"] {
        let write = write.replace('$', source);
        let script = format!(
            "{{ const n = 3000, many = Array.from({{ length: n }}, (_, i) => ({{ i }}));
                {setup}; const found = () => [{values}].map(read).join(''); full(); young();
                {write}; young(); churn(); young(); churn(); const first = found();
                {write}; young(); churn(); full(); churn(); first + found() }}"
        );
        let expected = "7".repeat(2 * values.split(", ").count());
        assert_eq!(run(&mut engine(), &script), expected, "{script}");
    }
}

#[test]
fn large_arrays_keep_what_is_written_to_them() {
    let list = "const a = many.slice()";
    for (write, values) in [
        (
            "a[0] = $; a[1500] = $; a[2999] = $",
            "a[0], a[1500], a[2999]",
        ),
        ("a.push($)", "a[3000], a.at(-1)"),
        ("a[a.length] = $", "a[3000], a.at(-1)"),
        ("a.push($, 1, $)", "a[3000], a.at(-1)"),
        (
            "a.pop(); a.pop(); a.push($); a.pop(); a.push($)",
            "a.at(-1)",
        ),
        ("a.push($); a.shift(); a.shift()", "a.at(-1)"),
        (
            "a[2000] = $; a.splice(5, 500)",
            "a.find((v) => v.i === undefined)",
        ),
        (
            "a[2000] = $; a.reverse()",
            "a.find((v) => v.i === undefined)",
        ),
        (
            "a[2000] = $; a.length = 2001; a.push($)",
            "a[2000], a.at(-1)",
        ),
        ("a[2000] = $; a[90000000] = $", "a[2000], a[90000000]"),
        ("a[2000] = $; a.unshift($)", "a[0], a[2001]"),
        (
            "Reflect.set(a, 700, $); Object.assign(a, { 701: $ })",
            "a[700], a[701]",
        ),
        (
            "for (let i = 0; i < n; i++) a[i * 641 % n] = $",
            "a[0], a[1], a[641], a[2999]",
        ),
    ] {
        assert_kept(list, write, values);
    }
    let numbers = "const a = many.map((_, i) => i)";
    assert_kept(numbers, "a[2000] = $; a.push($)", "a[2000], a.at(-1)");
    let holes = "const a = many.slice(); delete a[2000]";
    assert_kept(holes, "a[2000] = $", "a[2000]");
}

#[test]
fn a_list_that_gets_old_while_it_is_filled_keeps_all_results() {
    let map = "a = many.map((value, i) => { if (i % 600 === 599) young(); \
        return i % 600 === 1 || i % 600 === 598 ? $ : value })";
    assert_kept("let a", map, "a[1], a[598], a[601], a[2401], a[2998]");
    let filter = "a = many.filter((_, i, all) => { if (i % 600 === 599) young(); \
        if (i % 600 === 0) all[i + 1] = $; if (i % 600 === 2) all[i - 1] = null; return true })";
    assert_kept("let a", filter, "a[1], a[601], a[2401]");
}

#[test]
fn large_collections_keep_what_is_written_to_them() {
    let map = "const m = new Map(many.map((value) => [value.i, value])), key = {}";
    for (write, values) in [
        ("m.set(5, $); m.set(2900, $)", "m.get(5), m.get(2900)"),
        ("m.set('new', $); m.set(key, $)", "m.get('new'), m.get(key)"),
        ("m.set('new', $); m.delete(5)", "m.get('new')"),
        (
            "m.set('new', $); for (let i = 0; i < 2900; i++) m.delete(i)",
            "m.get('new')",
        ),
        ("m.set('new', $); m.clear(); m.set(1, $)", "m.get(1)"),
        (
            "for (const k of m.keys()) if (k < n) m.set(k, $)",
            "m.get(0), m.get(2999)",
        ),
    ] {
        assert_kept(map, write, values);
    }
    let set = "const s = new Set(many), last = () => [...s].at(-1)";
    assert_kept(set, "s.add($)", "last()");
    let write = "s.add($); for (let i = 0; i < 2900; i++) s.delete(many[i])";
    assert_kept(set, write, "last()");
}

#[test]
fn large_dictionaries_keep_what_is_written_to_them() {
    let object = "const o = {}; for (const value of many) o['key' + value.i] = value";
    for (write, values) in [
        ("o.key7 = $; o.key2900 = $", "o.key7, o.key2900"),
        ("o.fresh = $; o['other' + n] = $", "o.fresh, o.other3000"),
        ("o.fresh = $; delete o.key5; o.key5 = $", "o.fresh, o.key5"),
        (
            "o.fresh = $; for (let i = 0; i < 2900; i++) delete o['key' + i]",
            "o.fresh",
        ),
        (
            "Object.defineProperty(o, 'key7', { value: $, writable: true })",
            "o.key7",
        ),
    ] {
        assert_kept(object, write, values);
    }
    let global = "for (const value of many) globalThis['key' + value.i] = value;
        const set = (v) => { key7 = v; key2900 = v }; for (let i = 0; i < 9; i++) set(i)";
    for (write, values) in [
        (
            "set($)",
            "key7, key2900, globalThis.key7, globalThis.key2900",
        ),
        ("globalThis.key8 = $; globalThis.fresh = $", "key8, fresh"),
        (
            "set($); delete globalThis.key7; key7 = $",
            "key7, globalThis.key7, key2900",
        ),
    ] {
        assert_kept(global, write, values);
    }
}

#[test]
fn large_dictionaries_keep_young_symbol_keys() {
    let script = "{
        const o = {};
        for (let i = 0; i < 600; i++) o['key' + i] = i;
        full();
        (() => { o[Symbol(['k', 'ept'].join(''))] = 1; })();
        young();
        churn();
        young();
        const other = Symbol('other');
        const own = Object.getOwnPropertySymbols(o);
        [own.length, own[0].description, o[own[0]], other in o].join()
    }";
    assert_eq!(run(&mut engine(), script), "1,kept,1,false");
}
