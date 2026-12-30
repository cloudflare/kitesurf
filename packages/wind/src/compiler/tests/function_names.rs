// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inferred function and class names from object literals and initializers.

use alloc::string::String;

fn eval(source: &str) -> String {
    super::eval_both(source)
}

#[test]
fn object_literal_member_names() {
    let cases: &[(&str, &str)] = &[
        ("({ id: function(){} }).id.name", "id"),
        ("({ id: () => {} }).id.name", "id"),
        ("({ id: class {} }).id.name", "id"),
        ("({ id: function*(){} }).id.name", "id"),
        (
            r#"Object.getOwnPropertyDescriptor({ get id(){} }, "id").get.name"#,
            "get id",
        ),
        (
            r#"var o = { set id(v){} }; Object.getOwnPropertyDescriptor(o, "id").set.name"#,
            "set id",
        ),
        (
            r#"Object.getOwnPropertyDescriptor({get b(){}},"b").get.name"#,
            "get b",
        ),
        (
            r#"Object.getOwnPropertyDescriptor({set b(v){}},"b").set.name"#,
            "set b",
        ),
        ("({ id(){} }).id.name", "id"),
        ("({m(){}}).m.name", "m"),
        (r#"var k = "x"; ({ [k]: function(){} }).x.name"#, "x"),
        (
            r#"var m = Symbol("method"); ({ [m](){} })[m].name"#,
            "[method]",
        ),
        ("var s = Symbol(); ({ [s]: function(){} })[s].name", ""),
        (
            r#"var s = Symbol("test262"); ({ get [s](){} }); Object.getOwnPropertyDescriptor(({ get [s](){} }), s).get.name"#,
            "get [test262]",
        ),
        (
            "({ [Symbol.iterator]: function(){} })[Symbol.iterator].name",
            "[Symbol.iterator]",
        ),
        (
            "({[Symbol.iterator](){}})[Symbol.iterator].name",
            "[Symbol.iterator]",
        ),
        (r#"({ "a b": function(){} })["a b"].name"#, "a b"),
        ("({ 123: function(){} })[123].name", "123"),
        ("({ x: function x(){} }).x.name", "x"),
        ("var f = function(){}; ({ p: f }).p.name", "f"),
        (r#"({ "*": function*(){} })["*"].name"#, "*"),
        (
            r#"var d = Object.defineProperty({}, "x", {value: function(){}}); Object.getOwnPropertyDescriptor(d, "x").value.name"#,
            "value",
        ),
        ("({set: function(){}}).set.name", "set"),
        ("var o = { m() { return this === o } }; o.m()", "true"),
        (
            "class B { m() { return 1 } }; class C extends B { m() { return super.m() + 1 } }; new C().m()",
            "2",
        ),
        (
            "(function(){ var n; var C = class { static f = (n = this.name) }; return n })()",
            "C",
        ),
        (
            "function C(arg){ this.length = 0 }; [1,2].map(function(){}).length",
            "2",
        ),
        (
            "var n; (function(){ return class { static f = (n = this.name) } })(); n",
            "",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn named_function_expression_binding_assignments() {
    let cases: &[(&str, &str)] = &[
        (
            r#"let r; let f = function F(){ F = 1; return F }; (f() === f) + ":" + (typeof F === "undefined")"#,
            "true:true",
        ),
        (
            r#"let r; let f = function F(){ r = (F = 1); return F }; (f() === f) + ":" + (r === 1)"#,
            "true:true",
        ),
        (
            r#"let r; let f = function F(){ r = (F &&= 5); return F }; (f() === f) + ":" + (r === 5)"#,
            "true:true",
        ),
        (
            r#"let r; let f = function F(){ (() => { F = 1 })(); r = F; return F }; (f() === f) + ":" + (r === f)"#,
            "true:true",
        ),
        (
            r#"let n = 0; let f = function F(){ n += (F = 2); return F }; (f() === f) + ":" + (n === 2)"#,
            "true:true",
        ),
        (
            r#"let f = function F(){ F++; return F }; f() === f"#,
            "true",
        ),
        (
            r#"let f = function F(){ "use strict"; F = 1 }; try { f(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"let f = function F(){ "use strict"; F++; return F }; try { f(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"let f = function F(){ "use strict"; F &&= 1 }; try { f(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (r#"var f = function F(){ return F }; f() === f"#, "true"),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

/// The name does not cost the function its other properties, their order or its `prototype`, and
/// it is not one that makes code look like that of `eval`.
#[test]
fn inferred_names_come_with_the_code() {
    let cases: &[(&str, &str)] = &[
        (
            "var f = function (a, b) {}; Object.getOwnPropertyNames(f).join() + f.name + f.length",
            "length,name,prototypef2",
        ),
        (
            "let g = (a) => a; const h = async () => 1; g.name + h.name + Object.hasOwn(g, 'prototype')",
            "ghfalse",
        ),
        (
            "var x; x = function () {}; x.name + (x.prototype.constructor === x)",
            "xtrue",
        ),
        (
            "var { a = () => 1, b = 2 } = {}; var [c = function () {}] = []; a.name + c.name + ((d = () => 0) => d.name)()",
            "acd",
        ),
        (
            "var named = function own() {}; var w; w ||= () => 1; named.name + w.name",
            "ownw",
        ),
        (
            "var e = () => 1; Object.defineProperty(e, 'name', { value: 'z' }); e.name + delete e.name + e.name",
            "ztrue",
        ),
        (
            "var script = function () { return typeof script + script.name }; script()",
            "functionscript",
        ),
        (
            "var list = []; for (let i = 0; i < 3; i++) { const each = () => i; list.push(each.name + each()) } list.join()",
            "each0,each1,each2",
        ),
        (
            "var bound = function (a, b, c) {}; var twice = bound.bind(null, 1).bind(null, 2); twice.name + twice.length + bound.bind().name",
            "bound bound bound1bound bound",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
