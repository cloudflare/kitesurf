// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::ErrorKind;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn rejected_const_stores_do_not_overwrite_the_binding() {
    for assignment in [
        "x = 2",
        "x += 2",
        "x &&= 2",
        "x++",
        "--x",
        "y = ++x",
        "y = x += 2",
    ] {
        let source = format!(
            "(function (arg) {{ const x = arg; var y; try {{ {assignment}; }} \
             catch (e) {{ return [e instanceof TypeError, x, y].join(); }} \
             return 'no error'; }})(1)"
        );
        assert_eq!(eval(&source), "true,1,", "{assignment}");
    }
    let source = "var n = 0; function f() { \
        const x = { valueOf() { n++; return 3; } }; \
        try { x++; } catch (e) { return [e instanceof TypeError, n, typeof x].join(); } \
    } f()";
    assert_eq!(eval(source), "true,1,object");
}

#[test]
fn bigint_property_names_use_exact_decimal_strings() {
    let source = r#"
        let obj = { 9_007_199_254_740_993n: 1, 0x10n() { return 2; }, get 0b11n() { return 3; } };
        let { 0x20_0000_0000_0001n: exact, 0o20n: method } = obj;
        class C {
            1n() { return 4; }
            static get 0xFn() { return 5; }
            0b1_10n = 6;
        }
        let c = new C();
        [obj['9007199254740993'], exact, method(), obj[3], c[1](), C[15], c[6]].join();
    "#;
    assert_eq!(eval(source), "1,1,2,3,4,5,6");
    for source in ["({1n})", "({-1n: 1})", "let {1n} = {};"] {
        let error = crate::eval_fresh(source).unwrap_err();
        assert_eq!(error.kind, ErrorKind::SyntaxError, "{source}");
    }
}

#[test]
fn numeric_property_names_print_like_numbers() {
    for (source, expected) in [
        (
            "[...[]]; Object.keys({ 1e21: 0, 1e-7: 0, 0.0000001: 0, .5: 0, 0x10: 0, 1_000: 0, \
             1n: 0, 09: 0, 010: 0 }).join()",
            "1,8,9,16,1000,1e+21,1e-7,0.5",
        ),
        (
            "const { 1e21: a, 0.0000001: b, 09: c, ...rest } = { 1e21: 1, 1e-7: 2, 9: 3, 7: 4 }; \
             [a, b, c, Object.keys(rest)].join()",
            "1,2,3,7",
        ),
        (
            "let a, b; ({ 1e21: a, 1e-7: b = 5 } = { 1e21: 1 }); [a, b].join()",
            "1,5",
        ),
        ("(function ({ 1e21: a }) { return a; })({ 1e21: 6 })", "6"),
        (
            "class C { static 1e21 = () => 1; static 1e-7() {} static get 2e21() { return 1; } } \
             const { get } = Object.getOwnPropertyDescriptor(C, 2e21); \
             [C[1e21].name, C[1e-7].name, get.name].join()",
            "1e+21,1e-7,get 2e+21",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn large_numeric_keys_keep_their_unsigned_names_on_element_misses() {
    let source = r#"
        var o = { "2147483648": 11, "-2147483648": 22, "4294967295": 33, "-1": 44 };
        var p = new Proxy({}, { get(t, k) { return k; } });
        [o[2147483648], o[4294967295], p[2147483648], p[4294967294], p[4294967295]].join()
    "#;
    assert_eq!(eval(source), "11,33,2147483648,4294967294,4294967295");
    let source = "var a = []; a[4294967295] = 5; \
        [a.length, a[4294967295], a['4294967295']].join()";
    assert_eq!(eval(source), "0,5,5");
}

#[test]
fn local_updates_convert_once_and_keep_the_original_on_throw() {
    let source = "var calls = 0; function f(x) { var before = x++; return [before, x]; } \
        var pair = f({ valueOf() { calls++; return 7n; } }); \
        function g(x) { try { x--; } catch (e) { return x === e; } } \
        var o = { valueOf() { throw this; } }; \
        [calls, typeof pair[0], ...pair, g(o), Object.is(f(-0)[0], -0)].join()";
    assert_eq!(eval(source), "1,bigint,7,8,true,true");
}

#[test]
fn element_references_accept_a_symbol_from_key_conversion() {
    let source = "var s = Symbol(), o = {}, log = ''; \
        var k = { [Symbol.toPrimitive](hint) { log += hint; return s; } }; \
        o[k] = 3; o[k] += 2; var old = o[k]++; [old, o[k], log].join()";
    assert_eq!(eval(source), "5,6,stringstringstringstring");
}

#[test]
fn bigint_member_updates_step_by_one_n() {
    let source = "var o = { p: 1n }, k = 'p'; \
        var r = [o.p++, o.p, ++o.p, o.p--, --o.p, o[k]++, ++o[k], o[k]--, --o[k], o.p]; \
        r.join() + ':' + typeof r[0] + typeof o.p";
    assert_eq!(eval(source), "1,2,3,3,1,1,3,3,1,1:bigintbigint");
    let source = "class C { #x = 1n; run() { return [this.#x++, ++this.#x, this.#x--]; } } \
        new C().run().join()";
    assert_eq!(eval(source), "1,3,3");
}

#[test]
fn bigint_super_updates_step_by_one_n_and_convert_keys_once() {
    let source = "class A { get x() { this.log.push('get'); return this.v; } \
            set x(v) { this.log.push('set'); this.v = v; } } \
        class B extends A { run(k) { return [super.x++, ++super.x, super[k]--, --super[k]]; } } \
        var b = new B(); b.log = []; b.v = 1n; \
        var r = b.run({ toString() { b.log.push('key'); return 'x'; } }); \
        r.join() + ':' + b.v + ':' + typeof b.v + ':' + b.log.join()";
    assert_eq!(
        eval(source),
        "1,3,3,1:1:bigint:get,set,get,set,key,get,set,key,get,set"
    );
}

#[test]
fn member_updates_convert_old_value_with_to_numeric_once() {
    let source = "var calls = 0; \
        var o = { s: '5', t: '5', d: new Date(5), n: null, u: undefined, b: true, z: -0, \
            v: { valueOf() { calls++; return 41n; } } }; \
        var r = [o.s++, typeof o.s, o.s, ++o.t, o.d++, o.d, o.n++, o.u--, o.b++, \
            Object.is(o.z--, -0), o.z, o.v++, typeof o.v, o.v, calls]; \
        r.join()";
    assert_eq!(
        eval(source),
        "5,number,6,6,5,6,0,NaN,1,true,-1,41,bigint,42,1"
    );
    let error = crate::eval_fresh("var o = { v: Symbol(), w: 1n }; o.v++").expect_err("symbol");
    assert_eq!(error.kind, ErrorKind::TypeError);
}

#[test]
fn member_updates_evaluate_object_key_and_accessors_once() {
    let source = "var log = [], v = 10n; \
        var o = { get p() { log.push('get'); return v; }, set p(x) { log.push('set'); v = x; } }; \
        function obj() { log.push('obj'); return o; } \
        var key = { toString() { log.push('key'); return 'p'; } }; \
        var r = [obj()[key]++, --obj()[key]]; \
        r.join() + ':' + v + ':' + log.join()";
    assert_eq!(eval(source), "10,10:10:obj,key,get,set,obj,key,get,set");
}

#[test]
fn with_rewrite_skips_numeric_update_operands() {
    for count in 28..=40 {
        let keys = (0..count).map(|i| format!("'k{i}'")).collect::<Vec<_>>();
        let script = format!(
            "var keys = [{}], box = {{ n: 1n }}; with (box) {{ n++; }} String(box.n)",
            keys.join(",")
        );
        assert_eq!(eval(&script), "2");
    }
}

#[test]
fn logical_assignment_names_only_anonymous_values_assigned_to_identifiers() {
    for (op, init) in [("&&=", "1"), ("||=", "0"), ("??=", "null")] {
        for expr in ["() => 1", "function () {}", "class {}"] {
            let source = format!(
                "var global = {init}; global {op} {expr}; \
                 function f() {{ let local = {init}; local {op} {expr}; \
                    let expr = {init}; return [local.name, (expr {op} {expr}).name]; }} \
                 [global.name, f()].join()"
            );
            assert_eq!(eval(&source), "global,local,expr", "{source}");
        }
    }
    let source = "var o = {}, named, existing = function kept() {}; \
        o.m ||= function () {}; named ??= function explicit() {}; existing ||= () => 1; \
        [o.m.name, named.name, existing.name].join()";
    assert_eq!(eval(source), ",explicit,kept");
}

#[test]
fn compound_member_addition_keeps_plus_semantics() {
    assert_eq!(eval("var o = { s: '5', b: 1n }; o.s += 1; o.s"), "51");
    let error = crate::eval_fresh("var o = { b: 1n }; o.b += 1").expect_err("mixed add");
    assert_eq!(error.kind, ErrorKind::TypeError);
}

#[test]
fn function_names_do_not_call_the_public_define_property() {
    let source = r#"
        var original = Object.defineProperty, calls = 0, f, g;
        Object.defineProperty = function () {
            calls++;
            return original.apply(Object, arguments);
        };
        try {
            f = (x) => x;
            g = function named() {};
        } finally {
            Object.defineProperty = original;
        }
        var d = Object.getOwnPropertyDescriptor(f, "name");
        [calls, f.name, f.length, g.name, d.writable, d.enumerable, d.configurable].join()
    "#;
    assert_eq!(eval(source), "0,f,1,named,false,false,true");
}

#[test]
fn a_left_symbol_is_rejected_before_the_right_operand_converts() {
    for op in ["-", "*", "/", "%", "**", "&", "|", "^", "<<", ">>", ">>>"] {
        for left in ["Symbol()", "({ valueOf() { return Symbol() } })"] {
            let source = format!(
                "(() => {{ let ran = 0; const r = {{ valueOf() {{ ran++; return 1 }} }}; \
                 try {{ {left} {op} r }} catch (e) {{ return e.name + ran }} }})()"
            );
            assert_eq!(eval(&source), "TypeError0", "{left} {op}");
        }
    }
    let plus = "(() => { let ran = 0; const r = { valueOf() { ran++; return 1 } }; \
        try { Symbol() + r } catch (e) { return e.name + ran } })()";
    assert_eq!(eval(plus), "TypeError1");
}
