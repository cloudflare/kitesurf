// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

use crate::error::ErrorKind;

fn assert_vm_clean(engine: &crate::Engine) {
    let vm = &engine.realm().vm;
    assert_eq!(vm.native_depth, 0);
    assert_eq!(vm.stack_weight, 0);
    assert!(vm.frames.is_empty());
}

fn install_compare(engine: &mut crate::Engine, depth: usize) {
    let script = format!(
        r#"
function expectedDeep(leaf) {{
    try {{ return '['.repeat({depth}) + JSON.stringify(leaf) + ']'.repeat({depth}); }}
    catch (e) {{ return e.name + ': ' + e.message; }}
}}
function actualDeep(leaf) {{
    try {{
        var v = leaf;
        for (var i = 0; i < {depth}; i++) v = [v];
        return JSON.stringify(v);
    }} catch (e) {{ return e.name + ': ' + e.message; }}
}}
function checkLeaf(make) {{
    var e = expectedDeep(make());
    var a = actualDeep(make());
    return a === e ? 'ok' : ('expected ' + e.slice(0, 120) + ' got ' + a.slice(0, 120));
}}
function checkStateful(make, cleanup) {{
    var e;
    try {{ e = '['.repeat({depth}) + JSON.stringify(make()) + ']'.repeat({depth}); }}
    catch (err) {{ e = err.name + ': ' + err.message; }}
    cleanup();
    var a;
    try {{
        var v = make();
        for (var i = 0; i < {depth}; i++) v = [v];
        a = JSON.stringify(v);
    }} catch (err) {{ a = err.name + ': ' + err.message; }}
    cleanup();
    return a === e ? 'ok' : ('expected ' + e.slice(0, 120) + ' got ' + a.slice(0, 120));
}}
"#,
        depth = depth
    );
    engine.eval_script(&script).expect("compare helper");
}

#[test]
fn stringifies_deep_containers_past_512() {
    let big = if cfg!(feature = "gc_zeal") || cfg!(miri) {
        560
    } else {
        10_000
    };
    let mut engine = crate::Engine::new().expect("engine");
    for depth in [512usize, 513, 560, big] {
        let arrays = format!(
            "var a = 1; for (var i = 0; i < {depth}; i++) a = [a]; \
             JSON.stringify(a).length"
        );
        assert_eq!(
            engine.eval_script(&arrays).expect("arrays"),
            format!("{}", depth * 2 + 1)
        );
        let objects = format!(
            "var a = 1; for (var i = 0; i < {depth}; i++) a = {{a: a}}; \
             JSON.stringify(a).length"
        );
        assert_eq!(
            engine.eval_script(&objects).expect("objects"),
            format!("{}", depth * 6 + 1)
        );
        let alternating = format!(
            "var a = 1; for (var i = 0; i < {depth}; i++) a = [{{a: a}}]; \
             JSON.stringify(a).length"
        );
        assert_eq!(
            engine.eval_script(&alternating).expect("alternating"),
            format!("{}", depth * 8 + 1)
        );
    }
    for leaf in ["{}", "[]"] {
        let outer = 512usize;
        let script = format!(
            "var a = JSON.parse('{leaf}'); for (var i = 0; i < {outer}; i++) a = [a]; \
             JSON.stringify(a) === '['.repeat({outer}) + '{leaf}' + ']'.repeat({outer})"
        );
        assert_eq!(
            engine.eval_script(&script).expect("empty leaf"),
            "true",
            "leaf {leaf}"
        );
    }
    let siblings = "var d = 1; for (var i = 0; i < 540; i++) d = [d]; \
                    var s = JSON.stringify([d, d]); \
                    s === '[' + '['.repeat(540) + '1' + ']'.repeat(540) + ',' + \
                         '['.repeat(540) + '1' + ']'.repeat(540) + ']'";
    assert_eq!(engine.eval_script(siblings).expect("siblings"), "true");
    let null_proto = "var a = 1; \
                      for (var i = 0; i < 600; i++) { \
                          var o = Object.create(null); o.a = a; a = o; \
                      } \
                      JSON.stringify(a).length";
    assert_eq!(engine.eval_script(null_proto).expect("null proto"), "3601");
    for call in [
        "JSON.stringify(a, null)",
        "JSON.stringify(a, undefined, \"\")",
        "JSON.stringify(a, 123, 0)",
    ] {
        let script = format!("var a = 1; for (var i = 0; i < 600; i++) a = [a]; {call}.length");
        assert_eq!(engine.eval_script(&script).expect("plain args"), "1201");
    }
}

#[test]
fn deep_stringify_matches_shallow_semantics() {
    let depth = if cfg!(feature = "gc_zeal") || cfg!(miri) {
        520
    } else {
        530
    };
    let mut engine = crate::Engine::new().expect("engine");
    install_compare(&mut engine, depth);
    let cases = [
        "checkLeaf(function () { return [1,,3]; })",
        "(function () { \
             Array.prototype[1] = 'x'; \
             try { return checkLeaf(function () { return [1,,3]; }); } \
             finally { delete Array.prototype[1]; } \
         })()",
        "checkLeaf(function () { \
             return [new Number(5), new String('hi'), new Boolean(false)]; \
         })",
        "checkLeaf(function () { return Object(1n); })",
        "checkLeaf(function () { return 1n; })",
        "(function () { \
             BigInt.prototype.toJSON = function () { return String(this); }; \
             try { return checkLeaf(function () { return 1n; }); } \
             finally { delete BigInt.prototype.toJSON; } \
         })()",
        "checkLeaf(function () { \
             return [JSON.rawJSON('123'), JSON.rawJSON('true')]; \
         })",
        "checkLeaf(function () { return [new Date(0), new Date(NaN)]; })",
        "checkLeaf(function () { \
             return [{a: Symbol('s'), b: undefined, c: function () {}, d: 1}, \
                     [Symbol('s'), undefined, function () {}, 1]]; \
         })",
        "checkLeaf(function () { \
             var o = {}; for (var i = 0; i < 80; i++) o['p' + i] = i; return o; \
         })",
        "checkLeaf(function () { return {'2': 2, 'b': 3, '1': 1}; })",
        "checkLeaf(function () { return [-0, NaN, Infinity, -Infinity]; })",
        r#"checkLeaf(function () {
            return {u: 'caf\u00e9', e: 'A\n\t\"\\\/', lone: '\ud800', pair: '\ud83d\ude00'};
        })"#,
    ];
    for source in cases {
        assert_eq!(
            engine.eval_script(source).expect("leaf compare"),
            "ok",
            "{source}"
        );
    }
}

#[test]
fn deep_stringify_tojson_getters_proxies_and_mutations() {
    let scaled = cfg!(feature = "gc_zeal") || cfg!(miri);
    let depth = if scaled { 520 } else { 530 };
    let chain = if scaled { 540 } else { 600 };
    let mut engine = crate::Engine::new().expect("engine");
    install_compare(&mut engine, depth);
    let chain_script = format!(
        r#"
var v = 1;
for (var i = 0; i < {chain}; i++) {{
    (function (next) {{
        v = {{ a: next, toJSON: function () {{ return {{ a: next }}; }} }};
    }})(v);
}}
var s = JSON.stringify(v);
s.length === {length} && s.endsWith('{{"a":1}}' + '}}'.repeat({closes}))
"#,
        length = chain * 6 + 1,
        closes = chain - 1
    );
    assert_eq!(
        engine.eval_script(&chain_script).expect("toJSON chain"),
        "true"
    );
    let cases = [
        "checkLeaf(function () { \
             return {a: {toJSON: function () { return undefined; }}, b: 1}; \
         })",
        "checkLeaf(function () { \
             return [{toJSON: function () { return undefined; }}]; \
         })",
        "checkStateful(function () { \
             var parent = { \
                 a: {toJSON: function () { \
                     delete parent.b; \
                     Object.prototype.toJSON = function () { return 'X'; }; \
                     return 1; \
                 }}, \
                 b: 2, \
                 c: {} \
             }; \
             return parent; \
         }, function () { delete Object.prototype.toJSON; })",
        "checkLeaf(function () { \
             var o = {}; \
             Object.defineProperty(o, 'a', { \
                 enumerable: true, \
                 configurable: true, \
                 get: function () { o.b = 20; delete o.c; return 1; } \
             }); \
             o.b = 2; o.c = 3; return o; \
         })",
        "checkLeaf(function () { \
             var a = [1, 2, 3, 4]; \
             Object.defineProperty(a, '0', { \
                 enumerable: true, \
                 configurable: true, \
                 get: function () { a.length = 2; return 1; } \
             }); \
             return a; \
         })",
        "checkLeaf(function () { return [new Proxy({a: 1, b: [2, 3]}, {})]; })",
        "checkLeaf(function () { return [new Proxy([1, 2, 3], {})]; })",
        "checkLeaf(function () { return [new Proxy(function () {}, {})]; })",
        "checkLeaf(function () { \
             var r = Proxy.revocable({a: 1}, {}); r.revoke(); return r.proxy; \
         })",
    ];
    for source in cases {
        assert_eq!(
            engine.eval_script(source).expect("mutation compare"),
            "ok",
            "{source}"
        );
    }
}

#[test]
fn deep_stringify_cycles_and_dag() {
    let mut engine = crate::Engine::new().expect("engine");
    let above = "var n = []; for (var i = 0; i <= 600; i++) n.push({a: null}); \
                 for (var i = 0; i < 600; i++) n[i].a = n[i + 1]; \
                 n[600].a = n[10]; JSON.stringify(n[0])";
    let below = "var n = []; for (var i = 0; i <= 1000; i++) n.push({a: null}); \
                 for (var i = 0; i < 1000; i++) n[i].a = n[i + 1]; \
                 n[1000].a = n[600]; JSON.stringify(n[0])";
    let self_cycle = "var n = []; for (var i = 0; i <= 600; i++) n.push({a: null}); \
                      for (var i = 0; i < 600; i++) n[i].a = n[i + 1]; \
                      n[600].a = n[600]; JSON.stringify(n[0])";
    let getter_cycle = "var n = []; for (var i = 0; i <= 599; i++) n.push({a: null}); \
                        for (var i = 0; i < 599; i++) n[i].a = n[i + 1]; \
                        var leaf = {}; \
                        Object.defineProperty(leaf, 'a', { \
                            enumerable: true, \
                            get: function () { return n[10]; } \
                        }); \
                        n[599].a = leaf; JSON.stringify(n[0])";
    let tojson_cycle = "var n = []; for (var i = 0; i <= 599; i++) n.push({a: null}); \
                        for (var i = 0; i < 599; i++) n[i].a = n[i + 1]; \
                        n[599].a = {toJSON: function () { return n[10]; }}; \
                        JSON.stringify(n[0])";
    for source in [above, below, self_cycle, getter_cycle, tojson_cycle] {
        let error = engine.eval_script(source).expect_err("cycle");
        assert_eq!(error.kind, ErrorKind::TypeError);
        assert_eq!(
            error.message.as_str(),
            "Converting circular structure to JSON"
        );
    }
    let dag = "var shared = {x: 1}; var v = {a: shared, b: shared}; \
               for (var i = 0; i < 600; i++) v = {a: v}; \
               var s = JSON.stringify(v); \
               s === '{\"a\":'.repeat(600) + \
                    '{\"a\":{\"x\":1},\"b\":{\"x\":1}}' + \
                    '}'.repeat(600)";
    assert_eq!(engine.eval_script(dag).expect("dag"), "true");
}

#[test]
fn deep_stringify_replacer_indent_limit_and_fuel() {
    let cases = [
        "var v = 1; for (var i = 0; i < 600; i++) v = {a: v}; \
         JSON.stringify(v, null, 1)",
        "var v = 1; for (var i = 0; i < 600; i++) v = {a: v}; \
         JSON.stringify(v, function (k, v) { return v; })",
        "var v = 1; for (var i = 0; i < 600; i++) v = {a: v}; \
         JSON.stringify(v, ['a'])",
    ];
    for source in cases {
        let mut engine = crate::Engine::new().expect("engine");
        let error = engine.eval_script(source).expect_err("limit");
        assert_eq!(error.kind, ErrorKind::RangeError);
        assert_eq!(error.message.as_str(), "Maximum call stack size exceeded");
        assert_vm_clean(&engine);
    }
    let mut fueled = crate::Engine::new().expect("engine");
    fueled
        .eval_script("globalThis.deep = 1; for (var i = 0; i < 600; i++) deep = {a: deep}; 0")
        .expect("setup");
    fueled.realm_mut().vm.reset_fuel(10);
    let error = fueled
        .eval_script("JSON.stringify(deep)")
        .expect_err("fuel exhausted");
    assert_eq!(error.kind, ErrorKind::InternalError);
    assert_eq!(error.message.as_str(), crate::vm::FUEL_EXHAUSTED_MESSAGE);
    fueled.realm_mut().vm.reset_fuel(u64::MAX);
}

#[test]
fn deep_stringify_gc_zeal_roots_open_containers() {
    let depth = if cfg!(feature = "gc_zeal") || cfg!(miri) {
        520
    } else {
        530
    };
    let script = format!(
        r#"
var v = "leaf";
for (var i = 0; i < {depth}; i++) {{
    (function (idx, next) {{
        if (idx % 2 === 0) {{
            var o = {{}};
            Object.defineProperty(o, "k" + idx + "_" + "x".repeat(32), {{
                enumerable: true,
                configurable: true,
                get: function () {{ return "g" + idx + "_" + "y".repeat(32); }}
            }});
            o["n" + idx + "_" + "z".repeat(32)] = next;
            if (idx % 4 === 0) {{
                o.toJSON = function () {{
                    var r = {{}};
                    r["t" + idx + "_" + "w".repeat(32)] = next;
                    return r;
                }};
            }}
            v = o;
        }} else {{
            var a = [];
            a[0] = "a" + idx + "_" + "q".repeat(32);
            a[1] = next;
            v = a;
        }}
    }})(i, v);
}}
JSON.stringify(v).length
"#
    );
    let mut engine = crate::Engine::new().expect("engine");
    let length: usize = engine
        .eval_script(&script)
        .expect("gc zeal roots")
        .parse()
        .expect("length");
    assert!(length > depth * 8, "length {length}");
}

#[test]
fn stringify_depth_511_and_512_inline_array_boundaries() {
    let depth_guard = r#"
        function wrap(inner, n) {
            var d = inner;
            for (var i = 0; i < n; i++) d = { a: d };
            return d;
        }
        var e = JSON.stringify(wrap({ a: [] }, 511));
        var n = JSON.stringify(wrap({ a: [1, 2, 3] }, 511));
        var ok1 = e.length === 3074 && e.endsWith('{"a":[]}' + '}'.repeat(511));
        var ok2 = n.length === 3079 && n.endsWith('{"a":[1,2,3]}' + '}'.repeat(511));
        function rangeErr(inner) {
            try { JSON.stringify(wrap(inner, 512), null, 1); return 'no'; }
            catch (err) { return err.name; }
        }
        var plain1 = JSON.stringify(wrap({ a: [] }, 512)).length;
        var plain2 = JSON.stringify(wrap({ a: [1, 2, 3] }, 512)).length;
        [ok1, ok2, plain1, plain2, rangeErr({ a: [] }), rangeErr({ a: [1, 2, 3] })].join('|')
    "#;
    assert_eq!(
        crate::eval_fresh(depth_guard).expect("depth guard"),
        "true|true|3080|3085|RangeError|RangeError"
    );
}

#[test]
fn deep_stringify_sparse_arrays_match_shallow_and_chrome() {
    let mut engine = crate::Engine::new().expect("engine");
    install_compare(&mut engine, 600);
    let long_start = format!("[{}1]", "null,".repeat(1100));
    let long_middle = format!("[1{},3]", ",null".repeat(1099));
    let long_end = format!("[1{}]", ",null".repeat(1100));
    let cases: &[(&str, &str, &str)] = &[
        (
            "return new Array(2**32 - 1);",
            "",
            "RangeError: Invalid string length",
        ),
        (
            "var a = new Array(2000000); a.length = 2; a[1] = 1; return a;",
            "",
            "[null,1]",
        ),
        (
            "var a = new Array(2000000); a.length = 3; a[0] = 1; a[2] = 3; return a;",
            "",
            "[1,null,3]",
        ),
        (
            "var a = new Array(2000000); a.length = 2; a[0] = 1; return a;",
            "",
            "[1,null]",
        ),
        (
            "var a = new Array(2000000); a.length = 1101; a[1100] = 1; return a;",
            "",
            &long_start,
        ),
        (
            "var a = new Array(2000000); a.length = 1101; a[0] = 1; a[1100] = 3; \
             return a;",
            "",
            &long_middle,
        ),
        (
            "var a = new Array(2000000); a.length = 1101; a[0] = 1; return a;",
            "",
            &long_end,
        ),
        (
            "var a = new Array(2000000); a.length = 5; \
             a[0] = { toJSON: function () { a[4] = 9; return undefined; } }; \
             a[1] = 2; return a;",
            "",
            "[null,2,null,null,9]",
        ),
        (
            "var a = new Array(2000000); a.length = 5; a[1] = 2; \
             Object.defineProperty(a, 0, { enumerable: true, configurable: true, \
                 get: function () { a[4] = 9; return 1; } }); return a;",
            "",
            "[1,2,null,null,9]",
        ),
        (
            "var a = new Array(2000000); a.length = 5; \
             a[0] = { toJSON: function () { a.length = 2; return undefined; } }; \
             a[1] = 2; a[4] = 9; return a;",
            "",
            "[null,2,null,null,null]",
        ),
        (
            "var a = new Array(2000000); a.length = 5; a[4] = 9; \
             Object.defineProperty(a, 0, { enumerable: true, configurable: true, \
                 get: function () { a.length = 2; return 1; } }); return a;",
            "",
            "[1,null,null,null,null]",
        ),
        (
            "var a = new Array(2000000); a.length = 5; a[0] = 1; a[4] = 9; \
             a[0] = { toJSON: function () { Array.prototype[2] = 'p'; return 1; } }; \
             return a;",
            "delete Array.prototype[2];",
            "[1,null,\"p\",null,9]",
        ),
        (
            "var a = new Array(2000000); a.length = 4; a[3] = 'x'; \
             Object.defineProperty(Array.prototype, 1, { \
                 get: function () { return 'g'; }, configurable: true }); return a;",
            "delete Array.prototype[1];",
            "[null,\"g\",null,\"x\"]",
        ),
        (
            "var t = new Array(2000000); t.length = 5; t[1] = 2; t[4] = 3; \
             return new Proxy(t, {});",
            "",
            "[null,2,null,null,3]",
        ),
        (
            "var t = new Array(2000000); t.length = 4; t[2] = 7; \
             return new Proxy(t, { get: function (target, key, receiver) { \
                 if (key === '1') return 'hit'; \
                 return Reflect.get(target, key, receiver); \
             } });",
            "",
            "[null,\"hit\",7,null]",
        ),
        (
            "var a = new Array(2000000); a.length = 4; a[2] = 5; \
             Object.setPrototypeOf(a, Object.create(null)); return a;",
            "",
            "[null,null,5,null]",
        ),
        (
            "var inner = new Array(2000000); inner.length = 4; inner[2] = 7; \
             var outer = new Array(2000000); outer.length = 5; \
             outer[1] = inner; outer[4] = 9; return outer;",
            "",
            "[null,[null,null,7,null],null,null,9]",
        ),
        (
            "var a = []; \
             a[0] = { toJSON: function () { throw new TypeError('stop'); } }; \
             a.length = 2**32 - 1; return a;",
            "",
            "RangeError: Invalid string length",
        ),
    ];
    for &(make, cleanup, expected) in cases {
        let deep_script =
            format!("checkStateful(function () {{ {make} }}, function () {{ {cleanup} }})");
        assert_eq!(
            engine.eval_script(&deep_script).expect("deep compare"),
            "ok",
            "{make}"
        );
        let shallow_script = format!(
            "(function () {{ var r; try {{ r = JSON.stringify((function () {{ {make} }})()); }} \
             catch (e) {{ r = e.name + ': ' + e.message; }} finally {{ {cleanup} }} \
             return r; }})()"
        );
        assert_eq!(
            engine.eval_script(&shallow_script).expect("shallow"),
            expected,
            "{make}"
        );
    }
}

#[test]
fn deep_stringify_sparse_bounds_fuel_and_string_limit() {
    for leaf in [
        "new Array(1e8)",
        "new Array(2**32 - 1)",
        "new Proxy(new Array(1e8), {})",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        let setup = format!(
            "var leaf = {leaf}; globalThis.deep = leaf; \
             for (var i = 0; i < 600; i++) deep = [deep]; 0"
        );
        engine.eval_script(&setup).expect("setup");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine
            .eval_script("JSON.stringify(deep)")
            .expect_err("fuel");
        assert_eq!(error.kind, ErrorKind::InternalError, "{leaf}");
        assert_eq!(
            error.message.as_str(),
            crate::vm::FUEL_EXHAUSTED_MESSAGE,
            "{leaf}"
        );
        assert_vm_clean(&engine);
    }
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .realm_mut()
        .vm
        .heap
        .strings
        .set_max_string_units(1_000);
    let setup = "var a = new Array(2000000); \
        a[1000] = { toJSON: function () { throw new TypeError(\"stop\"); } }; \
        globalThis.deep = a; \
        for (var i = 0; i < 600; i++) deep = [deep]; 0";
    engine.eval_script(setup).expect("setup");
    let error = engine
        .eval_script("JSON.stringify(deep)")
        .expect_err("string limit");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message.as_str(), "Invalid string length");
    assert_vm_clean(&engine);
}

#[test]
fn deep_stringify_non_dense_array_length_limit_order() {
    let order = r#"(function () {
        var out = [], clean = function () { delete Array.prototype[1]; };
        function deep(v) { for (var i = 0; i < 600; i++) v = [v]; return v; }
        function t(make, c) {
            var l = [], r;
            try { r = "length " + JSON.stringify(deep(make(l))).length; }
            catch (e) { r = e.name + ": " + e.message; }
            if (c) c(); out.push(r + " calls=" + l.length);
        }
        var th = function(l){return{toJSON:function(){l.push(1);throw new TypeError("stop");}};};
        t(function (l) {
            var a = []; a[0] = th(l); a.length = 4294967295; return a;
        });
        [4294967295, 268435456, 268435440].forEach(function (n) {
            t(function (l) {
                Array.prototype[1] = "x"; var a = []; a[0] = th(l); a.length = n; return a;
            }, clean);
        });
        t(function (l) {
            var a = []; Object.defineProperty(a, 0, { enumerable: true,
                get: function () { l.push(1); throw new TypeError("stop"); } });
            a.length = 4294967295; return a;
        });
        [4294967295, 268435440].forEach(function (n) {
            t(function (l) {
                return new Proxy(new Array(n), { get: function (o, k) {
                    if (k === "0") { l.push(1); throw new TypeError("stop"); }
                    return o[k];
                } });
            });
        });
        function run(n) {
            var l = [], r, p = new Proxy([], { get: function (o, k) {
                if (k === "length") return n;
                if (k === "0") { l.push(1); throw new TypeError("stop"); }
                return o[k];
            } });
            try { r = "length " + JSON.stringify(deep(p)).length; }
            catch (e) { r = e.name + ": " + e.message; }
            out.push(r + " calls=" + l.length);
        }
        [268435444, 268435445, 9007199254740991].forEach(run);
        return out.join("|");
    })()"#;
    let re = "RangeError: Invalid string length calls=0";
    let te = "TypeError: stop calls=1";
    let exp = [re, re, re, te, re, re, te, te, re, re].to_vec();
    assert_eq!(crate::eval_fresh(order).expect("deep order"), exp.join("|"));
    let small = r#"(function () {
        function deep(v) { for (var i = 0; i < 600; i++) v = [v]; return v; }
        function run(n) {
            var l = [], r, p = new Proxy([], { get: function (o, k) {
                if (k === "length") return n;
                if (k === "0") { l.push(1); throw new TypeError("stop"); }
                return o[k];
            } });
            try { r = "length " + JSON.stringify(deep(p)).length; }
            catch (e) { r = e.name + ": " + e.message; }
            return r + " calls=" + l.length;
        }
        return run(1000) + "|" + run(1001);
    })()"#;
    let expected = "TypeError: stop calls=1|RangeError: Invalid string length calls=0";
    for limit in [2_000u32, 2_001] {
        let mut engine = crate::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        vm.heap.strings.set_max_string_units(limit);
        assert_eq!(engine.eval_script(small).expect("limit"), expected);
        assert_vm_clean(&engine);
    }
}
