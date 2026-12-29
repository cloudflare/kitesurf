// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A proxy of a function is a function. Pages wrap callbacks this way to watch or limit calls.

use alloc::format;

use crate::Engine;

#[test]
fn a_proxied_function_is_a_callback_everywhere() {
    for (source, expected) in [
        ("'abc'.replace(/b/, p((m) => m + m))", "abbc"),
        ("'abc'.replace('b', p((m) => m + m))", "abbc"),
        ("'abcb'.replaceAll(/b/g, p(() => '-'))", "a-c-"),
        (
            "const r = /a/; r.exec = p(() => null); r.test('a')",
            "false",
        ),
        (
            "const s = []; new Map([[1, 2]]).forEach(p((v, k) => s.push(k, v))); s.join()",
            "1,2",
        ),
        (
            "const s = []; new Set([3]).forEach(p((v) => s.push(v))); s.join()",
            "3",
        ),
        ("Map.groupBy([1, 2, 3], p((x) => x % 2)).size", "2"),
        (
            "new Set({ [Symbol.iterator]: p(() => [7].values()) }).size",
            "1",
        ),
        (
            "new Set({ [Symbol.iterator]: () => { let n = 0; return { next: p(() => ({ done: n++ > 1, value: n })) } } }).size",
            "2",
        ),
        (
            "[...new Set([1]).union({ size: 1, has: p(() => true), keys: p(() => [2].values()) })].join()",
            "1,2",
        ),
        (
            "Date.prototype[Symbol.toPrimitive].call({ toString: p(() => 't') }, 'string')",
            "t",
        ),
        (
            "new Date({ [Symbol.toPrimitive]: p(() => 5) }).getTime()",
            "5",
        ),
        // A proxy of anything else is not one.
        ("'abc'.replace(/b/, new Proxy({}, {}))", "a[object Object]c"),
        (
            "try { new Map().forEach(new Proxy({}, {})) } catch (e) { e.name }",
            "TypeError",
        ),
    ] {
        let source = format!("const p = (f) => new Proxy(f, {{}}); {source}");
        let result = crate::eval_fresh(&source);
        assert_eq!(result.as_deref(), Ok(expected), "{source}");
    }
}

#[test]
fn a_proxied_function_can_be_a_microtask() {
    let mut engine = Engine::new().expect("engine");
    let source = "var ran = 0; queueMicrotask(new Proxy(() => { ran++ }, {})); ran";
    assert_eq!(engine.eval_script(source).expect("queue"), "0");
    assert_eq!(engine.eval_script("ran").expect("read"), "1");
}
