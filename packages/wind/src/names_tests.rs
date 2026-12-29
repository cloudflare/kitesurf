// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use super::*;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn every_name_has_its_own_text() {
    let parts: [&[u16]; 9] = [
        &[],
        &[0x61],
        &[0xD800],
        &[0xDFFF],
        &[0xFFFD],
        &[0xD83D, 0xDE00],
        // The first and the last character that stand for a surrogate, and the one after them.
        &[0xDBFC, 0xDC00],
        &[0xDBFD, 0xDFFF],
        &[0xDBFE, 0xDC00],
    ];
    let mut seen = std::collections::HashMap::new();
    for first in parts {
        for second in parts {
            for third in parts {
                let units = [first, second, third].concat();
                let name = from_units(&units);
                assert_eq!(to_units(&name), units);
                if let Some(before) = seen.insert(name.clone(), units.clone()) {
                    assert_eq!(before, units, "{name:?}");
                }
                if let Ok(text) = String::from_utf16(&units) {
                    assert_eq!(from_text(&text), name);
                    assert_eq!(has_stand_in(&name), name != text);
                }
            }
        }
    }
}

/// The names here differ only in a surrogate, or in what could stand for one.
const NAMES: &str = "const names = ['\\ud800', '\\ud801', '\\udc00', '\\ufffd', 'a\\ud800', '\\ud800a',
    '\\ud83d\\ude00', '\\ude00\\ud83d', '\\u{10f000}', '\\u{10f001}', '\\u{10f3fc}\\u{10f400}'];
    const fill = (o) => { names.forEach((name, i) => { o[name] = i }); return o };
    const same = (list) => list.length === names.length && list.every((name, i) => name === names[i]);";

#[test]
fn lone_surrogates_make_different_keys() {
    for check in [
        "names.every((name, i) => o[name] === i)",
        "names.every((name, i) => name in o && Object.hasOwn(o, name) && Reflect.get(o, name) === i)",
        "same(Object.keys(o)) && same(Reflect.ownKeys(o)) && same(Object.entries(o).map((e) => e[0]))",
        "(() => { const seen = []; for (const name in o) seen.push(name); return same(seen) })()",
        "(() => { const seen = []; for (const name in new Proxy(o, {})) seen.push(name); return same(seen) })()",
        "(() => { const seen = []; for (const name in Object.create(o)) seen.push(name); return same(seen) })()",
        "(() => { const seen = [], p = new Proxy(o, { get: (t, name) => seen.push(name) }); \
           names.forEach((name) => p[name]); return same(seen) })()",
        "same(Object.keys({ ...o })) && same(Object.keys(Object.assign({}, o)))",
        "same(Object.keys(Object.fromEntries(names.map((n) => [n, 1]))))",
        "same(Object.keys(Object.groupBy(names, (n) => n)))",
        "(delete o[names[0]], !(names[0] in o) && o[names[1]] === 1 && Object.keys(o).length === names.length - 1)",
        "names.every((name) => o[{ toString: () => name }] === o[name])",
        "names.every((name) => o[name + ''] === o[('x' + name).slice(1)])",
        "names.every((name) => ({ [name]() {} })[name].name === name)",
        "names.every((name) => Symbol.keyFor(Symbol.for(name)) === name && Symbol.for(name) === Symbol.for('' + name))",
        "new Set(names.map((name) => Symbol.for(name))).size === names.length",
        "new Map(names.map((n, i) => [n, i])).size === names.length && new Set(names).size === names.length",
        "(() => { const m = new Map(names.map((n, i) => [n, i])); return names.every((n, i) => m.get(n) === i) })()",
    ] {
        let source = format!("{NAMES} const o = fill({{}}); String({check})");
        assert_eq!(eval(&source), "true", "{check}");
    }
}

#[test]
fn literals_have_the_same_keys_as_computed_names() {
    for (literal, name) in [
        ("{ '\\ud800': 1 }", "'\\ud800'"),
        ("{ '\\ud800'() {} }", "'\\ud800'"),
        ("{ get '\\ud800'() { return 1 } }", "'\\ud800'"),
        ("new (class { '\\ud800' = 1 })", "'\\ud800'"),
        ("class { static '\\ud800'() {} }", "'\\ud800'"),
        ("{ '\u{10f000}': 1 }", "'\\u{10f000}'"),
        (
            "{ '\u{10f000}': 1, __proto__: null, ...{} }",
            "'\\u{10f000}'",
        ),
    ] {
        let source = format!(
            "const o = ({literal}), k = {name}; [k in o, '\\ud801' in o, '\\ufffd' in o,
                Reflect.ownKeys(o).includes(k)].join()"
        );
        assert_eq!(eval(&source), "true,false,false,true", "{literal}");
    }
    let source = "const { '\\ud800': a, '\\ud801': b } = { '\\ud800': 1, '\\ud801': 2 }; \
        const f = { get '\\ud800'() {} }; \
        const name = Object.getOwnPropertyDescriptor(f, '\\ud800').get.name; \
        [a, b, name === 'get \\ud800'].join()";
    assert_eq!(eval(source), "1,2,true");
}

/// Source text can have the surrogates themselves, and not only escapes for them.
#[test]
fn surrogates_in_source_text_are_the_same_keys() {
    let source = "const run = (key) => (0, eval)(`({ '${key}': 1 })`); \
        const keys = ['\\ud800', '\\udc01', '\\u{10f000}', '\\ud800-\\u{10f000}']; \
        String(keys.every((key) => { const o = run(key); return Object.keys(o)[0] === key && o[key] === 1 }))";
    assert_eq!(eval(source), "true");
}

#[test]
fn json_keeps_lone_surrogates_in_keys_and_values() {
    for (source, expected) in [
        (
            r#"JSON.stringify({ '\ud800': '\ud801', '\udc00a': 1 })"#,
            r#"{"\ud800":"\ud801","\udc00a":1}"#,
        ),
        (
            r#"JSON.stringify({ '\ud800': 1 }, (k, v) => v)"#,
            r#"{"\ud800":1}"#,
        ),
        (
            r#"JSON.stringify({ '\ud800': 1, '\ud801': 2 }, ['\ud801'])"#,
            r#"{"\ud801":2}"#,
        ),
        (
            r#"String(JSON.stringify({ '\u{10f000}': 1 }) === '{"\u{10f000}":1}')"#,
            "true",
        ),
        (
            r#"const o = JSON.parse('{"\\ud800":1,"\\ud801":2}'); [o['\ud800'], o['\ud801'], Object.keys(o).length].join()"#,
            "1,2,2",
        ),
        (
            r#"const o = JSON.parse('{"\ud800":"\ud801"}'); String(o['\ud800'] === '\ud801')"#,
            "true",
        ),
        (
            r#"const o = JSON.parse('{"\ud800\\n":"\ud801\\n"}'); String(o['\ud800\n'] === '\ud801\n')"#,
            "true",
        ),
        (
            r#"const o = JSON.parse('{"\u{10f000}":"\u{10f000}"}'); String(o['\u{10f000}'] === '\u{10f000}')"#,
            "true",
        ),
        (
            r#"const seen = []; JSON.parse('{"\ud800":"\ud801"}', (k, v, c) => { seen.push(k === '\ud800' && c.source === '"\ud801"'); return v }); seen.join()"#,
            "true,false",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

/// The compiler loads some names as strings: those that a rest pattern leaves out, and all that
/// come after a script has filled its table of names.
#[test]
fn names_in_constants_keep_their_surrogates() {
    let rest = "const { '\\ud800': a, ...rest } = { '\\ud800': 1, '\\ud801': 2 };
        [a, Object.keys(rest).length, rest['\\ud801']].join()";
    assert_eq!(eval(rest), "1,1,2");
    let count = if cfg!(feature = "gc_zeal") {
        10
    } else {
        66_000
    };
    let table: String = (0..count).map(|n| format!("t.n{n} = 0;")).collect();
    let full = format!(
        "const t = {{}}; {table} const o = {{ '\\ud800': 7 }};
         String(o[String.fromCharCode(0xd800)])"
    );
    assert_eq!(eval(&full), "7");
}
