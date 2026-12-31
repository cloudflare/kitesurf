// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;

#[track_caller]
fn check(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for &(source, expected) in cases {
        let actual = crate::eval_fresh(source).map_err(|error| error.to_string());
        if actual.as_deref() != Ok(expected) {
            failures.push(format!(
                "{source}\n    got {actual:?}\n    expected {expected:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn stringify_writes_integer_keys_first_and_keeps_every_member() {
    check(&[
        (
            "var o = {k: 2}; o[1] = 9; JSON.stringify(o)",
            r#"{"1":9,"k":2}"#,
        ),
        ("JSON.stringify({k: 2, 1: 9})", r#"{"1":9,"k":2}"#),
        (
            "JSON.stringify({b: 1, 10: 2, 2: 3, a: 4, 0: 5})",
            r#"{"0":5,"2":3,"10":2,"b":1,"a":4}"#,
        ),
        (
            "var o = {b: 1}; o[70000] = 2; o[3] = 3; JSON.stringify(o)",
            r#"{"3":3,"70000":2,"b":1}"#,
        ),
        (
            "var o = {'01': 1, '-1': 2, '1.5': 3, '4294967295': 4, 7: 5}; JSON.stringify(o)",
            r#"{"7":5,"01":1,"-1":2,"1.5":3,"4294967295":4}"#,
        ),
        (
            "var o = {}; for (var i = 0; i < 80; i++) o['k' + i] = i; o[5] = 1; JSON.stringify(o).slice(0, 18)",
            r#"{"5":1,"k0":0,"k1""#,
        ),
        (
            "var o = {a: 1, 2: 2}; delete o.a; o[1] = 3; JSON.stringify(o)",
            r#"{"1":3,"2":2}"#,
        ),
        (
            "var o = {1: 'a', b: 0}; o[1] = 'c'; JSON.stringify(o)",
            r#"{"1":"c","b":0}"#,
        ),
        (
            "JSON.stringify({b: {y: 1, 1: 2}, 3: [1]}, null, 1)",
            "{\n \"3\": [\n  1\n ],\n \"b\": {\n  \"1\": 2,\n  \"y\": 1\n }\n}",
        ),
        (
            "var o = {a: 1}; o[2] = undefined; o[1] = function () {}; JSON.stringify(o)",
            r#"{"a":1}"#,
        ),
        (
            "var o = JSON.parse('{\"b\":1,\"2\":3,\"1\":4}'); o[1] = 7; [JSON.stringify(o), Object.keys(o).join()].join('|')",
            r#"{"1":7,"2":3,"b":1}|1,2,b"#,
        ),
        (
            "(function () { return JSON.stringify(arguments); })(4, 5)",
            r#"{"0":4,"1":5}"#,
        ),
        ("JSON.stringify(new Uint8Array([3, 4]))", r#"{"0":3,"1":4}"#),
    ]);
}

#[test]
fn stringify_uses_the_current_length_of_arrays() {
    check(&[
        ("var a = [1, 2, 3]; a.x = 1; JSON.stringify(a)", "[1,2,3]"),
        (
            "var a = [1, 2, 3]; a.x = 1; a.y = 2; delete a.x; JSON.stringify(a)",
            "[1,2,3]",
        ),
        (
            "var a = JSON.parse('[1]'); a.push(2); JSON.stringify(a)",
            "[1,2]",
        ),
        (
            "var a = JSON.parse('[1,2,3]'); a.pop(); JSON.stringify(a)",
            "[1,2]",
        ),
        (
            "var a = JSON.parse('[1,2,3]'); a.length = 0; JSON.stringify(a)",
            "[]",
        ),
        ("JSON.stringify([1, , 3])", "[1,null,3]"),
        (
            "var a = [1, 2]; Object.defineProperty(a, 0, {value: 5}); JSON.stringify(a)",
            "[5,2]",
        ),
        (
            "var a = [1, 2]; Object.defineProperty(a, 1, {get() { return 6; }}); JSON.stringify(a)",
            "[1,6]",
        ),
    ]);
}

#[test]
fn parsed_arrays_own_the_properties_added_to_them() {
    check(&[
        (
            "var a = JSON.parse('[1,2,3]'); a.total = 5; [a.total, a.length, a.join()].join('|')",
            "5|3|1,2,3",
        ),
        (
            "var others = []; for (var i = 0; i < 40; i++) { var o = {}; \
                 for (var j = 0; j < 14; j++) o['p' + j] = i * 100 + j; others.push(o); } \
                 for (var n = 1; n < 40; n++) { \
                   var a = JSON.parse('[' + '7,'.repeat(n - 1) + '7]'); \
                   for (var j = 0; j < 14; j++) a['q' + j] = 'x'; delete a.q3; } \
                 var bad = 0; others.forEach((o, i) => { \
                   for (var j = 0; j < 14; j++) if (o['p' + j] !== i * 100 + j) bad++; }); bad",
            "0",
        ),
    ]);
}

#[test]
fn direct_stringify_falls_back_for_to_json_on_objects_functions_prototypes_and_bigint() {
    check(&[
        (
            "var o = {a: 1}; Object.defineProperty(o, 'toJSON', {value() { return 2; }}); JSON.stringify(o)",
            "2",
        ),
        ("var a = [1]; a.toJSON = () => 3; JSON.stringify(a)", "3"),
        (
            "var f = () => {}; f.toJSON = () => 4; JSON.stringify({f})",
            r#"{"f":4}"#,
        ),
        (
            "Function.prototype.toJSON = () => 5; var r = JSON.stringify({f: () => {}}); delete Function.prototype.toJSON; r",
            r#"{"f":5}"#,
        ),
        (
            "Object.prototype.toJSON = () => 6; var r1 = JSON.stringify({a: 1}); delete Object.prototype.toJSON; var r2 = JSON.stringify({a: 1}); r1 + '|' + r2",
            r#"6|{"a":1}"#,
        ),
        (
            "Object.defineProperty(Array.prototype, 'toJSON', {get() { return () => 7; }, configurable: true}); var r = JSON.stringify([1, 2]); delete Array.prototype.toJSON; r",
            "7",
        ),
        (
            "BigInt.prototype.toJSON = function() { return this.toString(); }; var r = JSON.stringify({a: 1n}); delete BigInt.prototype.toJSON; r",
            r#"{"a":"1"}"#,
        ),
    ]);
}

#[test]
fn direct_stringify_falls_back_for_getters_proxies_wrappers_and_array_holes() {
    check(&[
        (
            "var o = {a: 1, get b() { this.c = 2; return 3; }}; JSON.stringify(o) + '|' + o.c",
            r#"{"a":1,"b":3}|2"#,
        ),
        (
            "var s = Symbol('s'); var o = {a: 1}; Object.defineProperty(o, 'h', {get() { throw 1; }, enumerable: false}); Object.defineProperty(o, s, {get() { throw 2; }, enumerable: true}); JSON.stringify(o)",
            r#"{"a":1}"#,
        ),
        (
            "JSON.stringify(new Proxy({a: 1}, {get() { return 9; }}))",
            r#"{"a":9}"#,
        ),
        (
            "var p = new Proxy({}, {get(t, k) { return k === 'toJSON' ? () => 8 : t[k]; }}); JSON.stringify(Object.create(p))",
            "8",
        ),
        (
            "Array.prototype[1] = 7; var r = JSON.stringify([1, , 3]); delete Array.prototype[1]; r",
            "[1,7,3]",
        ),
        (
            "JSON.stringify({n: new Number(2), s: new String('hi'), b: new Boolean(false)})",
            r#"{"n":2,"s":"hi","b":false}"#,
        ),
        ("JSON.stringify({f: new Proxy(() => {}, {})})", "{}"),
    ]);
}

#[test]
fn direct_stringify_handles_cycles_latin1_surrogates_and_repeated_shapes() {
    check(&[
        (
            "var o = {}; o.self = o; o.toJSON = () => 'ok'; JSON.stringify(o)",
            r#""ok""#,
        ),
        (
            "var a = []; for (var i = 0; i < 10; i++) a.push({k: 'caf\\u00e9', u: '\\u2603', p: '\\ud83d\\ude00', l: '\\ud800'}); JSON.stringify(a[9])",
            "{\"k\":\"caf\u{e9}\",\"u\":\"\u{2603}\",\"p\":\"\u{1f600}\",\"l\":\"\\ud800\"}",
        ),
        (
            "JSON.stringify([-2147483648, -0, NaN, Infinity, -Infinity])",
            "[-2147483648,0,null,null,null]",
        ),
        (
            "JSON.stringify({a: 1}, null, '\\u00e9')",
            "{\n\u{e9}\"a\": 1\n}",
        ),
        (
            r#"var a = []; for (var i = 0; i < 8; i++) a.push(JSON.parse('{"__proto__":{"x":1},"b":2}')); JSON.stringify(a[7])"#,
            r#"{"__proto__":{"x":1},"b":2}"#,
        ),
        (
            "var a = []; for (var i = 0; i < 8; i++) a.push({b: i, 2: i, 0: i}); JSON.stringify(a[7])",
            r#"{"0":7,"2":7,"b":7}"#,
        ),
    ]);
}

#[test]
fn stringify_whole_array_past_shape_plan_threshold() {
    let latin1_expected = format!(
        "[{}]",
        (0..6)
            .map(|i| format!("{{\"caf\u{e9}\":{i},\"a\\\"b\\n\u{ff}\":\"x\u{1f600}\\ud800\"}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let surrogate_expected = format!(
        "[{}]",
        (0..6)
            .map(|i| format!("{{\"\u{1f600}\":{i},\"\\ud800\":{}}}", i + 1))
            .collect::<Vec<_>>()
            .join(",")
    );
    let proto_expected = format!(
        "[{}]",
        (0..6)
            .map(|i| format!("{{\"__proto__\":{{\"x\":{i}}},\"caf\u{e9}\":\"\\ud800\"}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    check(&[
        (
            r#"var a = []; for (var i = 0; i < 6; i++) a.push({'caf\u00e9': i, 'a"b\n\u00ff': 'x\ud83d\ude00\ud800'}); JSON.stringify(a)"#,
            latin1_expected.as_str(),
        ),
        (
            r#"var a = []; for (var i = 0; i < 6; i++) { var o = {}; o['\ud83d\ude00'] = i; o['\ud800'] = i + 1; a.push(o); } JSON.stringify(a)"#,
            surrogate_expected.as_str(),
        ),
        (
            r#"var a = []; for (var i = 0; i < 6; i++) a.push(JSON.parse('{"__proto__":{"x":' + i + '},"caf\\u00e9":"\\ud800"}')); JSON.stringify(a)"#,
            proto_expected.as_str(),
        ),
    ]);
}
#[test]
fn stringify_depth_guard_proto_invalidation_layout_omissions_and_chunking() {
    let error = crate::eval_fresh(
        "var o = {}; for (var i = 0; i < 600; i++) o = { a: o }; JSON.stringify(o, null, 1)",
    )
    .expect_err("depth");
    assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
    check(&[
        (
            "var r0 = JSON.stringify({a: 1}); Object.prototype.toJSON = () => 7; var r1 = JSON.stringify({a: 1}); delete Object.prototype.toJSON; var r2 = JSON.stringify({a: 1}); [r0, r1, r2].join('|')",
            r#"{"a":1}|7|{"a":1}"#,
        ),
        (
            "var r0 = JSON.stringify([1, 2]); Array.prototype.toJSON = () => 9; var r1 = JSON.stringify([1, 2]); delete Array.prototype.toJSON; var r2 = JSON.stringify([1, 2]); [r0, r1, r2].join('|')",
            "[1,2]|9|[1,2]",
        ),
        (
            "JSON.stringify({ a: undefined, b: 1, c: () => {}, d: 2 })",
            r#"{"b":1,"d":2}"#,
        ),
        (
            "JSON.stringify({ a: undefined, b: 1, c: () => {}, d: 2 }, null, 2)",
            "{\n  \"b\": 1,\n  \"d\": 2\n}",
        ),
        ("JSON.stringify({ a: undefined, b: () => {} })", "{}"),
        (
            "JSON.stringify([-2147483648, -100, -10, -1, 0, 1, 9, 10, 11, 99, 100, 2147483647])",
            "[-2147483648,-100,-10,-1,0,1,9,10,11,99,100,2147483647]",
        ),
        (
            "var o = { a: 1 }; JSON.stringify(o) + '|' + JSON.stringify({ a: undefined, b: 2 })",
            r#"{"a":1}|{"b":2}"#,
        ),
    ]);
    let mut engine = crate::Engine::new().expect("engine");
    let value = engine
        .eval_value("var o = { 'caf\\u00e9': 1 }; JSON.stringify(o); JSON.stringify(o)")
        .expect("latin1 key");
    let id = value.as_string().expect("string id");
    let vm = &engine.realm().vm;
    assert!(!vm.heap.strings.is_ascii(id));
    assert_eq!(
        vm.heap.strings.to_rust_string_lossy(id),
        "{\"caf\u{e9}\":1}"
    );
    let mut engine = crate::Engine::new().expect("engine");
    let value = engine
        .eval_value("var s = 'a'.repeat(600000); var r = JSON.stringify({ x: s }); r")
        .expect("ascii chunk");
    let id = value.as_string().expect("string id");
    let vm = &engine.realm().vm;
    assert_eq!(vm.heap.strings.len(id), 600008);
    assert!(vm.heap.strings.is_ascii(id));
    let text = vm.heap.strings.to_rust_string_lossy(id);
    assert!(text.starts_with("{\"x\":\"aaa"));
    assert!(text.ends_with("aaa\"}"));
    let mut engine = crate::Engine::new().expect("engine");
    let value = engine
        .eval_value(
            "var s = 'a'.repeat(600000); var r = JSON.stringify({ x: s, y: '\\u2603\\ud800' }); r",
        )
        .expect("wide chunk");
    let id = value.as_string().expect("string id");
    let vm = &engine.realm().vm;
    assert_eq!(vm.heap.strings.len(id), 600022);
    let text = vm.heap.strings.to_rust_string_lossy(id);
    assert!(text.ends_with(",\"y\":\"\u{2603}\\ud800\"}"));
}

#[test]
fn date_stringify_fast_path_and_prototype_invalidation() {
    check(&[
        (
            "JSON.stringify(new Date(0))",
            r#""1970-01-01T00:00:00.000Z""#,
        ),
        (
            "JSON.stringify({ at: new Date(0) })",
            r#"{"at":"1970-01-01T00:00:00.000Z"}"#,
        ),
        ("JSON.stringify(new Date(NaN))", "null"),
        ("JSON.stringify({ at: new Date(NaN) })", r#"{"at":null}"#),
        (
            "JSON.stringify([new Date(NaN), new Date(0)])",
            r#"[null,"1970-01-01T00:00:00.000Z"]"#,
        ),
        (
            "JSON.stringify(new Date(8.64e15))",
            r#""+275760-09-13T00:00:00.000Z""#,
        ),
        (
            "JSON.stringify(new Date(-8.64e15))",
            r#""-271821-04-20T00:00:00.000Z""#,
        ),
        (
            "JSON.stringify(new Date(Date.UTC(0, 0, 1)))",
            r#""1900-01-01T00:00:00.000Z""#,
        ),
        (
            "JSON.stringify(new Date(Date.UTC(10000, 0, 1)))",
            r#""+010000-01-01T00:00:00.000Z""#,
        ),
        (
            "var d = new Date(0); d.toJSON = () => 42; JSON.stringify({ at: d })",
            r#"{"at":42}"#,
        ),
        (
            "var d = new Date(0); d.toISOString = () => 'custom'; JSON.stringify({ at: d })",
            r#"{"at":"custom"}"#,
        ),
        (
            "var d = new Date(0); d.valueOf = () => NaN; JSON.stringify({ at: d })",
            r#"{"at":null}"#,
        ),
        (
            "var d = new Date(0); Object.defineProperty(d, Symbol.toPrimitive, { value: () => NaN }); JSON.stringify({ at: d })",
            r#"{"at":null}"#,
        ),
        (
            "var orig = Date.prototype.toJSON; Date.prototype.toJSON = () => 7; var r1 = JSON.stringify({ at: new Date(0) }); Date.prototype.toJSON = orig; var r2 = JSON.stringify({ at: new Date(0) }); [r1, r2].join('|')",
            r#"{"at":7}|{"at":"1970-01-01T00:00:00.000Z"}"#,
        ),
        (
            "var r0 = JSON.stringify({ at: new Date(0) }); var orig = Date.prototype.toISOString; Date.prototype.toISOString = () => 'custom'; var r1 = JSON.stringify({ at: new Date(0) }); Date.prototype.toISOString = orig; var r2 = JSON.stringify({ at: new Date(0) }); [r0, r1, r2].join('|')",
            r#"{"at":"1970-01-01T00:00:00.000Z"}|{"at":"custom"}|{"at":"1970-01-01T00:00:00.000Z"}"#,
        ),
        (
            "var orig = Date.prototype.valueOf; Date.prototype.valueOf = () => NaN; var r1 = JSON.stringify({ at: new Date(0) }); Date.prototype.valueOf = orig; var r2 = JSON.stringify({ at: new Date(0) }); [r1, r2].join('|')",
            r#"{"at":null}|{"at":"1970-01-01T00:00:00.000Z"}"#,
        ),
        (
            "var orig = Date.prototype[Symbol.toPrimitive]; Object.defineProperty(Date.prototype, Symbol.toPrimitive, { value: () => NaN, configurable: true }); var r1 = JSON.stringify({ at: new Date(0) }); Object.defineProperty(Date.prototype, Symbol.toPrimitive, { value: orig, writable: false, enumerable: false, configurable: true }); var r2 = JSON.stringify({ at: new Date(0) }); [r1, r2].join('|')",
            r#"{"at":null}|{"at":"1970-01-01T00:00:00.000Z"}"#,
        ),
        (
            "class SubDate extends Date {} JSON.stringify({ at: new SubDate(0) })",
            r#"{"at":"1970-01-01T00:00:00.000Z"}"#,
        ),
    ]);
    let err =
        crate::eval_fresh("JSON.stringify(new Proxy(new Date(0), {}))").expect_err("proxy date");
    assert_eq!(err.kind, crate::error::ErrorKind::TypeError);
}

#[test]
fn picked_stringify_fast_path_and_edge_cases() {
    check(&[
        (
            "JSON.stringify(new Date(0), ['a'])",
            r#""1970-01-01T00:00:00.000Z""#,
        ),
        (
            "JSON.stringify({ a: new Date(NaN), b: new Date(0) }, ['a', 'b'])",
            r#"{"a":null,"b":"1970-01-01T00:00:00.000Z"}"#,
        ),
        (
            "JSON.stringify({ a: 1, b: 2 }, [1, 'a', 1.0, -0, NaN, Infinity, -Infinity, null, undefined, true, {}, Symbol(), 1n])",
            r#"{"a":1}"#,
        ),
        (
            "JSON.stringify({ '0': 'z', 'NaN': 'n', 'Infinity': 'i', '-Infinity': 'ni', '-1': 'm' }, [-0, NaN, Infinity, -Infinity, -1])",
            r#"{"0":"z","NaN":"n","Infinity":"i","-Infinity":"ni","-1":"m"}"#,
        ),
        (
            "JSON.stringify([{ a: 1, b: 2 }, { a: 3, b: 4 }], ['a'])",
            r#"[{"a":1},{"a":3}]"#,
        ),
        ("JSON.stringify({ a: 1, b: 2 }, [])", "{}"),
        (
            "JSON.stringify({ a: 1, b: 2 }, 'ignored')",
            r#"{"a":1,"b":2}"#,
        ),
        ("JSON.stringify({ a: 1, b: 2 }, 42)", r#"{"a":1,"b":2}"#),
        ("JSON.stringify({ a: 1, b: 2 }, null)", r#"{"a":1,"b":2}"#),
        (
            "JSON.stringify({ a: 1, b: 2 }, ['a'], 2)",
            "{\n  \"a\": 1\n}",
        ),
        (
            r#"JSON.stringify({ 'caf\u00e9': 1, 'a"b': 2, '\ud800': 3, skip: 4 }, ['caf\u00e9', 'a"b', '\ud800'])"#,
            "{\"caf\u{e9}\":1,\"a\\\"b\":2,\"\\ud800\":3}",
        ),
        (
            "var o = {}; Object.defineProperty(o, 'h', { value: 7, enumerable: false }); JSON.stringify(o, ['h'])",
            r#"{"h":7}"#,
        ),
        (
            "JSON.stringify(Object.create({ a: 1 }), ['a'])",
            r#"{"a":1}"#,
        ),
        ("JSON.stringify({ a: 1 }, ['toString', 'a'])", r#"{"a":1}"#),
        (
            "JSON.stringify({}, ['__proto__'])",
            r#"{"__proto__":{"__proto__":null}}"#,
        ),
        (
            "var o = { a: 1, get b() { throw 'boom'; } }; JSON.stringify(o, ['a'])",
            r#"{"a":1}"#,
        ),
        (
            "var o = { a: 1, get b() { return 2; } }; JSON.stringify(o, ['b'])",
            r#"{"b":2}"#,
        ),
        (
            "var o = { a: 1 }; o.self = o; JSON.stringify(o, ['a'])",
            r#"{"a":1}"#,
        ),
        (
            "JSON.stringify({ 0: 'x', 1: 'y', a: 1 }, [1, '0', 1.0, -0, 'a'])",
            r#"{"1":"y","0":"x","a":1}"#,
        ),
        (
            "JSON.stringify({ '1.5': 'f', '2': 'two' }, [new String('1.5'), new Number(2)])",
            r#"{"1.5":"f","2":"two"}"#,
        ),
        (
            "JSON.stringify({ a: 1, b: 2, c: 3 }, ['a', 'a', 'b', 'a'])",
            r#"{"a":1,"b":2}"#,
        ),
        (
            "JSON.stringify({ 'true': 1, a: 2, 'null': 3 }, [true, null, undefined, {}, Symbol('s'), 'a'])",
            r#"{"a":2}"#,
        ),
        (
            "JSON.stringify({ 'true': 1, a: 2, 'null': 3 }, ['true', 'null', 'a'])",
            r#"{"true":1,"null":3,"a":2}"#,
        ),
        (
            "JSON.stringify({ a: Symbol('x'), b: 1, c: undefined }, ['a', 'b', 'c'])",
            r#"{"b":1}"#,
        ),
        (
            "JSON.stringify({ f: Object.assign(function () {}, { toJSON() { return 1; } }), a: 2 }, ['f', 'a'])",
            r#"{"f":1,"a":2}"#,
        ),
        (
            "JSON.stringify({ a: 1, toJSON() { return { a: 2, b: 3 }; } }, ['a', 'b'])",
            r#"{"a":2,"b":3}"#,
        ),
        (
            "JSON.stringify({ a: [{ a: 1, b: 2 }, { b: 3, a: 4 }] }, ['a', 'b'])",
            r#"{"a":[{"a":1,"b":2},{"a":4,"b":3}]}"#,
        ),
        (
            "var o = { a: 1, b: { a: 2, c: 3 } }; JSON.stringify(o, ['b', 'a'])",
            r#"{"b":{"a":2},"a":1}"#,
        ),
    ]);
    let error = crate::eval_fresh("var o = { a: 1 }; o.self = o; JSON.stringify(o, ['self'])")
        .expect_err("picked cycle");
    assert_eq!(error.kind, crate::error::ErrorKind::TypeError);
}
