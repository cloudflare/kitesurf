// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::error::ErrorKind;

#[test]
fn literal_eval_fast_path_skips_compilation_for_direct_indirect_and_script() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var tagJson = '[{\"tag\":\"alpha\",\"popularity\":100},\
             {\"tag\":\"beta\",\"popularity\":200}]';\
             function runDirect(s) { return eval(s); }\
             function runIndirect(s) { return (0, eval)(s); }\
             function runStrict(s) { 'use strict'; return eval(s); }\
             runDirect('1'); runIndirect('1'); runStrict('1');",
        )
        .expect("setup");

    let cases = [
        (
            "var a = runDirect('([1,1.5,-0,true,false,null,\"hi\"])');\
             [a[0], a[1], Object.is(a[2], -0), a[3], a[4], a[5] === null, a[6]].join('|')",
            "1|1.5|true|true|false|true|hi",
        ),
        ("runDirect('[10, 20, 30]').join(',')", "10,20,30"),
        (
            "JSON.stringify(runDirect('({\"a\":1,\"b\":[2,3],\"c\":{\"d\":true}})'))",
            "{\"a\":1,\"b\":[2,3],\"c\":{\"d\":true}}",
        ),
        (
            "JSON.stringify(runDirect('  (({\"x\":7})) ;;  '))",
            "{\"x\":7}",
        ),
        (
            "[runDirect('(\"str\")'), runDirect('(true)'), runDirect('(false)'),\
             runDirect('(null)') === null, runDirect('(42)'),\
             Object.is(runDirect('(-0)'), -0)].join('|')",
            "str|true|false|true|42|true",
        ),
        (
            "var a = runDirect('(' + tagJson + ')');\
             a.length + ':' + a[0].tag + ':' + a[1].popularity",
            "2:alpha:200",
        ),
        ("eval(...['({\"s\":9})']).s", "9"),
        ("runIndirect('({\"k\":11})').k", "11"),
        ("runIndirect('[4,5]').join(',')", "4,5"),
        ("runIndirect('(' + tagJson + ')')[1].tag", "beta"),
        (
            "var o = runDirect('({\"a\":1,\"b\":2,\"a\":3})');\
             JSON.stringify(o) + '|' + Object.keys(o).join(',')",
            "{\"a\":3,\"b\":2}|a,b",
        ),
        (
            "var o = runStrict('({\"a\":1,\"b\":2,\"a\":3})');\
             JSON.stringify(o) + '|' + Object.keys(o).join(',')",
            "{\"a\":3,\"b\":2}|a,b",
        ),
        (
            "Object.keys(runDirect('({\"b\":1,\"2\":2,\"a\":3,\"0\":4,\"-0\":5})')).join(',')",
            "0,2,b,a,-0",
        ),
        (
            "var s = runDirect('(\"a\\u2028b\\u2029c\")');\
             s.length + '|' + s.charCodeAt(1) + '|' + s.charCodeAt(3)",
            "5|8232|8233",
        ),
        ("runDirect('({\"k\":\"__proto__\"})').k", "__proto__"),
        (
            "JSON.stringify(runDirect(\"({'a':'b'})\"))",
            "{\"a\":\"b\"}",
        ),
        (
            "JSON.stringify(runDirect('({\"a\":[1,2,]})'))",
            "{\"a\":[1,2]}",
        ),
        (
            "JSON.stringify(runDirect('/*a*/({\"x\":/*b*/1})//c'))",
            "{\"x\":1}",
        ),
        (
            "JSON.stringify(runIndirect(\"({ name: 'app', ok: true, off: false, empty: null, n: -0, nums: [1, 2, 3,] })/*7*/\"))",
            "{\"name\":\"app\",\"ok\":true,\"off\":false,\"empty\":null,\"n\":0,\"nums\":[1,2,3]}",
        ),
        (
            "Object.is(runIndirect('({ n: -0 })').n, -0) + '|' + Object.is(runIndirect('({ n: 0 })').n, 0)",
            "true|true",
        ),
        (
            "var o = runDirect('({ a: 1, b: 2, a: 3, })'); JSON.stringify(o) + '|' + Object.keys(o).join(',')",
            "{\"a\":3,\"b\":2}|a,b",
        ),
        (
            "JSON.stringify(runIndirect('({ a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9 })'))",
            "{\"a\":1,\"b\":2,\"c\":3,\"d\":4,\"e\":5,\"f\":6,\"g\":7,\"h\":8,\"i\":9}",
        ),
        (
            "var c1 = \"({ name: 'app', routes: [{ path: '/' }, { path: '/b', ok: true }], n: 1 })\";\
             JSON.stringify(runIndirect(c1 + '/*1*/')) + '|' +\
             JSON.stringify(runIndirect(c1 + '/*2*/'))",
            "{\"name\":\"app\",\"routes\":[{\"path\":\"/\"},{\"path\":\"/b\",\"ok\":true}],\"n\":1}|{\"name\":\"app\",\"routes\":[{\"path\":\"/\"},{\"path\":\"/b\",\"ok\":true}],\"n\":1}",
        ),
        (
            "var s = \"[{ path: '/', view: 'a' }, { path: '/b', view: 'b', exact: true }, { path: '/c' }, { path: '/d', other: 9 }]\"; JSON.stringify(runIndirect(s)) + '|' + JSON.stringify(runIndirect(s))",
            "[{\"path\":\"/\",\"view\":\"a\"},{\"path\":\"/b\",\"view\":\"b\",\"exact\":true},{\"path\":\"/c\"},{\"path\":\"/d\",\"other\":9}]|[{\"path\":\"/\",\"view\":\"a\"},{\"path\":\"/b\",\"view\":\"b\",\"exact\":true},{\"path\":\"/c\"},{\"path\":\"/d\",\"other\":9}]",
        ),
        (
            "var s = \"[{ path: '/', view: 'a' }, { path: '/b', view: 'b', exact: true }, { path: '/c', view: 'c', other: 1 }, { path: '/d', view: 'd', path: '/e' }]\"; JSON.stringify(runIndirect(s)) + '|' + JSON.stringify(runIndirect(s)) + '|' + JSON.stringify(runIndirect(s))",
            "[{\"path\":\"/\",\"view\":\"a\"},{\"path\":\"/b\",\"view\":\"b\",\"exact\":true},{\"path\":\"/c\",\"view\":\"c\",\"other\":1},{\"path\":\"/e\",\"view\":\"d\"}]|[{\"path\":\"/\",\"view\":\"a\"},{\"path\":\"/b\",\"view\":\"b\",\"exact\":true},{\"path\":\"/c\",\"view\":\"c\",\"other\":1},{\"path\":\"/e\",\"view\":\"d\"}]|[{\"path\":\"/\",\"view\":\"a\"},{\"path\":\"/b\",\"view\":\"b\",\"exact\":true},{\"path\":\"/c\",\"view\":\"c\",\"other\":1},{\"path\":\"/e\",\"view\":\"d\"}]",
        ),
    ];
    for (script, expected) in cases {
        let before = engine.realm().vm.chunks.compiled_count();
        assert_eq!(engine.eval_script(script).expect(script), expected);
        assert_eq!(
            engine.realm().vm.chunks.compiled_count(),
            before + 1,
            "{script}"
        );
    }

    engine
        .eval_script(
            "var setterHits = 0;\
             Object.defineProperty(Object.prototype, 'litEvalSetter', {\
             configurable: true, set() { setterHits++; } });",
        )
        .expect("define setter");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine
            .eval_script(
                "var o = runDirect('({\"litEvalSetter\":7})');\
                 delete Object.prototype.litEvalSetter; setterHits + '|' + o.litEvalSetter"
            )
            .expect("bypass proto setter"),
        "0|7"
    );
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before + 1);

    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine.eval_script("([10, 20, 30]);").expect("top array"),
        "10,20,30"
    );
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    let before = engine.realm().vm.chunks.compiled_count();
    let top_obj = engine.eval_value("  (({\"x\":7})) ;;  ").expect("top obj");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    let atom = engine.realm_mut().vm.atoms.intern("topLitObj");
    engine.realm_mut().vm.declare_global(atom, top_obj, true);
    assert_eq!(engine.eval_script("topLitObj.x").expect("top x"), "7");

    let long_lit = format!("({{\"pad\":\"{}\"}})", "a".repeat(256));
    let id = engine.realm_mut().vm.heap.alloc_latin1(long_lit.as_bytes());
    let atom = engine.realm_mut().vm.atoms.intern("longLit");
    engine
        .realm_mut()
        .vm
        .declare_global(atom, crate::value::Value::from_string(id), true);
    assert_eq!(
        engine
            .eval_script("runDirect(longLit).pad.length")
            .expect("long"),
        "256"
    );
    assert!(!engine.realm().vm.heap.strings.is_shared(id));
}

#[test]
fn literal_eval_bailouts_preserve_js_semantics_and_errors() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "function runDirect(s) { return eval(s); }\
             function runStrict(s) { 'use strict'; return eval(s); }\
             JSON.parse('[{\"__proto__\":1,\"a\":2},{\"__proto__\":3,\"a\":4}]');\
             JSON.parse('{\"foo-bar\":1,\"b\":2}');\
             JSON.parse('{\"foo-bar\":1,\"b\":2}');\
             runDirect('1'); runStrict('1');",
        )
        .expect("setup");

    let cases = [
        (
            "var o = runDirect('({\"__proto__\":null,\"a\":1})');\
             (Object.getPrototypeOf(o) === null) + '|' + o.a",
            "true|1",
        ),
        (
            "var o = runDirect('({\"\\\\u005f_proto__\":null,\"a\":2})');\
             (Object.getPrototypeOf(o) === null) + '|' + o.a",
            "true|2",
        ),
        (
            "var o = runDirect('({\"__proto__\":{\"p\":5},\"a\":1})');\
             o.p + '|' + Object.prototype.hasOwnProperty.call(o, '__proto__')",
            "5|false",
        ),
        (
            "var o = runDirect('({\"__proto__\":42})');\
             (Object.getPrototypeOf(o) === Object.prototype) + '|' +\
             Object.prototype.hasOwnProperty.call(o, '__proto__')",
            "true|false",
        ),
        (
            "var a = runDirect('([{\"__proto__\":null,\"a\":5}])');\
             (Object.getPrototypeOf(a[0]) === null) + '|' + a[0].a",
            "true|5",
        ),
        ("typeof runDirect('{}')", "undefined"),
        ("runDirect('{\"a\"}')", "a"),
        (
            "[runDirect('(010)'), runDirect('(1.)'), runDirect('(.5)'),\
             runDirect('(0x10)'), runDirect('(1_0)')].join('|')",
            "8|1|0.5|16|10",
        ),
        ("runDirect('(\\u2028[1,2]\\u2029)').join(',')", "1,2"),
        ("JSON.stringify(runDirect('([1]),([2])'))", "[2]"),
        (
            "var hi = String.fromCharCode(0xD800), pua = String.fromCodePoint(0x10F000);\
             [runDirect('(\"' + hi + '\")').charCodeAt(0),\
              runDirect('(\"' + pua + '\")').codePointAt(0)].join('|')",
            "55296|1110016",
        ),
        ("runDirect('('.repeat(20) + '[7]' + ')'.repeat(20))[0]", "7"),
        (
            "var o = runDirect('({ __proto__: null, a: 1 })'); (Object.getPrototypeOf(o) === null) + '|' + o.a",
            "true|1",
        ),
        (
            "var o = runDirect(\"({ '__proto__': null, a: 2 })\"); (Object.getPrototypeOf(o) === null) + '|' + o.a",
            "true|2",
        ),
        (
            "var x = 9; JSON.stringify(runDirect('({ x, y: 1 })'))",
            "{\"x\":9,\"y\":1}",
        ),
        ("runDirect('({ get x() { return 7; } })').x", "7"),
        ("runDirect('({ m() { return 4; } })').m()", "4"),
        (
            "var a = runDirect('[1, , 3]'); (1 in a) + '|' + a.length",
            "false|3",
        ),
        ("var trueValue = 5; runDirect('({ a: trueValue })').a", "5"),
        ("typeof runDirect('({ b: 1n })').b", "bigint"),
        ("runDirect('({ a: 1 })//comment\\u2028; 42')", "42"),
        (
            "var o = runDirect('({ path: \"/\", view: \"a\", __proto__: null })'); (Object.getPrototypeOf(o) === null) + '|' + o.path",
            "true|/",
        ),
    ];
    for (script, expected) in cases {
        let before = engine.realm().vm.chunks.compiled_count();
        assert_eq!(engine.eval_script(script).expect(script), expected);
        assert!(
            engine.realm().vm.chunks.compiled_count() > before + 1,
            "{script}"
        );
    }

    let err_cases = [
        "runDirect('{\"a\":1}')",
        "runStrict('(010)')",
        "runDirect('({\"__proto__\":null,\"__proto__\":{}})')",
        "runDirect('({\"a\":1};)')",
        "runDirect('({ foo-bar: 1, b: 2 })')",
    ];
    for script in err_cases {
        let err = engine.eval_script(script).expect_err(script);
        assert_eq!(err.kind, ErrorKind::SyntaxError, "{script}");
    }

    let broken = "({\"a\": 1, \"b\": })";
    let via_eval = engine
        .eval_script(&format!("runDirect({broken:?})"))
        .expect_err("eval err");
    let via_parse = crate::parser::parse_direct_eval(
        broken,
        &mut engine.realm_mut().vm.atoms,
        false,
        crate::parser::EvalRules::default(),
    )
    .expect_err("parse err");
    assert_eq!(via_eval.kind, via_parse.kind);
    assert_eq!(via_eval.message, via_parse.message);
}

#[test]
fn literal_eval_respects_fuel_and_stack_depth() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1);
    let small = engine.eval_value("([1, 2])").expect("small within fuel");
    assert!(small.as_object().is_some());
    assert_eq!(engine.realm().vm.fuel, 1);

    let big = format!("[{}1]", "1,".repeat(50));
    let err = engine.eval_value(&big).expect_err("exhaust fuel");
    assert_eq!(err.kind, ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);

    engine.realm_mut().vm.reset_fuel(0);
    let err = engine.eval_value("([1])").expect_err("zero fuel literal");
    assert_eq!(err.kind, ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);

    engine.realm_mut().vm.reset_fuel(0);
    let err = engine
        .eval_value("({\"a\": })")
        .expect_err("syntax before fuel");
    assert_eq!(err.kind, ErrorKind::SyntaxError);

    engine.realm_mut().vm.reset_fuel(u64::MAX);
    let stack = engine
        .eval_script("function f(n) { return n === 0 ? eval('([1])') : f(n - 1); } f(9000);")
        .expect_err("call depth");
    assert_eq!(stack.kind, ErrorKind::RangeError);
    assert_eq!(stack.message, "Maximum call stack size exceeded");

    let deep = format!("{}1{}", "[".repeat(520), "]".repeat(520));
    let before = engine.realm().vm.chunks.compiled_count();
    match engine.eval_value(&deep) {
        Ok(v) => assert!(v.as_object().is_some()),
        Err(e) => assert_eq!(e.kind, ErrorKind::RangeError),
    }
    assert!(engine.realm().vm.chunks.compiled_count() > before);
}
