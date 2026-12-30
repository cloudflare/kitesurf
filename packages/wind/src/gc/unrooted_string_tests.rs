// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! String builtins and for-in keep converted strings alive while later arguments run page code.

use alloc::format;

use super::young_tests::{engine, run};
use crate::Engine;

fn root_len(engine: &mut Engine) -> usize {
    engine.realm_mut().vm.heap.roots.len()
}

const REUSE: &str = r#"
function reuse() {
    full();
    const junk = [];
    for (let i = 0; i < 64; i++) junk.push({ junk: i }, () => i, [i], "x" + i + "y");
    return junk.length;
}
"#;

fn check(engine: &mut Engine, name: &str, source: &str, expected: &str) {
    let source = format!("(() => {{ try {{ {source} }} catch (e) {{ return 'threw ' + e }} }})()");
    assert_eq!(run(engine, &source), expected, "{name}");
}

fn engine_with_reuse() -> Engine {
    let mut engine = engine();
    run(&mut engine, &format!("{REUSE}; 0"));
    engine
}

#[test]
fn string_methods_keep_converted_receivers_while_arguments_convert() {
    let mut engine = engine_with_reuse();
    let setup = r#"
        let tail = "world";
        const receiver = { toString() { return "hello " + tail } };
        const index = (n) => ({ valueOf() { reuse(); return n } });
        const text = (a, b) => ({ toString() { reuse(); return a + b } });
    "#;
    let cases: &[(&str, &str, &str)] = &[
        ("at", "String.prototype.at.call(receiver, index(6))", "w"),
        (
            "charAt",
            "String.prototype.charAt.call(receiver, index(6))",
            "w",
        ),
        (
            "charCodeAt",
            "String.prototype.charCodeAt.call(receiver, index(6))",
            "119",
        ),
        (
            "codePointAt",
            "String.prototype.codePointAt.call(receiver, index(6))",
            "119",
        ),
        (
            "endsWith",
            "String.prototype.endsWith.call(receiver, text(\"wor\", \"ld\"))",
            "true",
        ),
        (
            "startsWith",
            "String.prototype.startsWith.call(receiver, text(\"hel\", \"lo\"))",
            "true",
        ),
        (
            "includes",
            "String.prototype.includes.call(receiver, text(\"wor\", \"ld\"))",
            "true",
        ),
        (
            "indexOf",
            "String.prototype.indexOf.call(receiver, text(\"wor\", \"ld\"))",
            "6",
        ),
        (
            "lastIndexOf",
            "String.prototype.lastIndexOf.call(receiver, text(\"hel\", \"lo\"))",
            "0",
        ),
        (
            "slice",
            "String.prototype.slice.call(receiver, index(6), index(11))",
            "world",
        ),
        (
            "substring",
            "String.prototype.substring.call(receiver, index(6), index(11))",
            "world",
        ),
        (
            "substr",
            "String.prototype.substr.call(receiver, index(6), index(5))",
            "world",
        ),
        (
            "localeCompare",
            "String.prototype.localeCompare.call(receiver, text(\"hello \", \"world\"))",
            "0",
        ),
        #[cfg(feature = "intl")]
        (
            "Collator.compare",
            "new Intl.Collator().compare(receiver, text(\"hello \", \"world\"))",
            "0",
        ),
        (
            "normalize",
            "String.prototype.normalize.call(receiver, text(\"NF\", \"C\"))",
            "hello world",
        ),
        (
            "padStart",
            "String.prototype.padStart.call(receiver, index(15), text(\"-\", \"-\"))",
            "----hello world",
        ),
        (
            "padEnd",
            "String.prototype.padEnd.call(receiver, index(15), text(\"-\", \"-\"))",
            "hello world----",
        ),
        (
            "repeat",
            "String.prototype.repeat.call(receiver, index(2))",
            "hello worldhello world",
        ),
        (
            "concat",
            "String.prototype.concat.call(receiver, text(\"!\", \"!\"))",
            "hello world!!",
        ),
        (
            "link",
            "String.prototype.link.call(receiver, text(\"u\", \"\"))",
            "<a href=\"u\">hello world</a>",
        ),
    ];
    for &(name, call, expected) in cases {
        let source = format!("{setup} return {call}");
        check(&mut engine, name, &source, expected);
    }
}

#[test]
fn string_search_methods_keep_converted_searches_while_positions_convert() {
    let mut engine = engine_with_reuse();
    let setup = r#"
        const search = (a, b) => ({ toString() { return a + b } });
        const position = (n) => ({ valueOf() { reuse(); return n } });
    "#;
    let cases: &[(&str, &str, &str)] = &[
        (
            "endsWith",
            "String.prototype.endsWith.call(\"hello world\", search(\"wor\", \"ld\"), position(11))",
            "true",
        ),
        (
            "startsWith",
            "String.prototype.startsWith.call(\"hello world\", search(\"hel\", \"lo\"), position(0))",
            "true",
        ),
        (
            "includes",
            "String.prototype.includes.call(\"hello world\", search(\"wor\", \"ld\"), position(0))",
            "true",
        ),
        (
            "indexOf",
            "String.prototype.indexOf.call(\"hello world\", search(\"wor\", \"ld\"), position(0))",
            "6",
        ),
        (
            "lastIndexOf",
            "String.prototype.lastIndexOf.call(\"hello world\", search(\"wor\", \"ld\"), position(11))",
            "6",
        ),
    ];
    for &(name, call, expected) in cases {
        let source = format!("{setup} return {call}");
        check(&mut engine, name, &source, expected);
    }
}

#[test]
fn string_raw_keeps_the_raw_object_and_its_values() {
    let mut engine = engine_with_reuse();
    let cases: &[(&str, &str, &str)] = &[
        (
            "raw getter and substitution",
            r#"return String.raw({ get raw() { return ["a", "b"] } }, { toString() { reuse(); return "-" } })"#,
            "a-b",
        ),
        (
            "raw object through length value",
            r#"return String.raw({ get raw() { return { get length() { return { valueOf() { reuse(); return 1 } } }, 0: "a" } } })"#,
            "a",
        ),
        (
            "raw value through toString",
            r#"return String.raw({ get raw() { return { length: 1, get 0() { return { toString() { reuse(); return "a-b" } } } } } })"#,
            "a-b",
        ),
        (
            "length value through valueOf",
            r#"return String.raw({ raw: { get length() { return { valueOf() { reuse(); return 1 } } }, 0: "a" } })"#,
            "a",
        ),
    ];
    for &(name, source, expected) in cases {
        check(&mut engine, name, source, expected);
    }
}

#[test]
fn string_constructor_keeps_a_converted_argument_while_new_target_reads() {
    let mut engine = engine_with_reuse();
    let source = r#"
        let tail = "world";
        const text = { toString() { return "hello " + tail } };
        const newTarget = new Proxy(String, {
            get(target, key) { if (key === "prototype") reuse(); return target[key] },
        });
        return Reflect.construct(String, [text], newTarget).valueOf();
    "#;
    check(&mut engine, "String constructor", source, "hello world");
}

#[test]
fn for_in_proxy_keys_keep_their_text_while_descriptor_traps_collect() {
    let mut engine = engine_with_reuse();
    let source = r#"
        const target = {};
        for (let i = 100; i <= 120; i++) target[i] = i;
        const proxy = new Proxy(target, {
            getOwnPropertyDescriptor(t, key) {
                reuse();
                return Reflect.getOwnPropertyDescriptor(t, key);
            },
        });
        const keys = [];
        for (const key in proxy) keys.push(key);
        return keys.join();
    "#;
    let expected =
        "100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120";
    check(&mut engine, "for-in proxy keys", source, expected);
}

#[test]
fn string_methods_and_for_in_restore_the_root_stack() {
    let mut engine = engine_with_reuse();
    let before = root_len(&mut engine);
    let success = r#"{
        let tail = "world";
        const receiver = { toString() { return "hello " + tail } };
        String.prototype.slice.call(receiver, 6);
        String.prototype.endsWith.call(receiver, { toString() { return "wor" + "ld" } }, 11);
        String.raw({ raw: ["a", "b"] }, "-");
        } 0
    "#;
    assert_eq!(run(&mut engine, success), "0");
    assert_eq!(root_len(&mut engine), before);
    let failing = r#"{
        let tail = "world";
        const receiver = { toString() { return "hello " + tail } };
        try { String.prototype.slice.call(receiver, { valueOf() { throw new Error("stop") } }); } catch (e) {}
        try { String.prototype.includes.call(receiver, { toString() { throw new Error("stop") } }); } catch (e) {}
        try { String.prototype.normalize.call(receiver, { toString() { throw new Error("stop") } }); } catch (e) {}
        try { String.raw({ get raw() { return { get length() { throw new Error("stop") } } } }); } catch (e) {}
        try { String.prototype.link.call(receiver, { toString() { throw new Error("stop") } }); } catch (e) {}
        try {
            const p = new Proxy({ 100: 1 }, {
                getOwnPropertyDescriptor() { throw new Error("stop") },
            });
            for (const key in p) {}
        } catch (e) {}
        try {
            const p = new Proxy({ 100: 1 }, {
                getOwnPropertyDescriptor() { return undefined; },
                getPrototypeOf() { throw new Error("stop"); },
            });
            for (const key in p) {}
        } catch (e) {}
        } 0
    "#;
    run(&mut engine, failing);
    assert_eq!(root_len(&mut engine), before);
}
