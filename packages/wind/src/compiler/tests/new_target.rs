// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;

fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        // The single-pass compiler rejects array spread, which selects the AST compiler.
        for prefix in ["", "[...[]]; "] {
            let source = format!(
                "(() => {{ {prefix}try {{ return String((0, eval)({body:?})) }} \
                 catch (e) {{ return e.name }} }})()"
            );
            let got = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
            assert_eq!(got, *expected, "{body}");
        }
    }
}

#[test]
fn arrows_and_direct_eval_share_the_enclosing_new_target() {
    check(&[
        (
            "function F(){ this.t = (() => new.target)() === F } new F().t",
            "true",
        ),
        (
            "function F(){ this.g = () => () => new.target } new F().g()() === F",
            "true",
        ),
        (
            "function F(){ return (() => new.target)() } F()",
            "undefined",
        ),
        (
            "function F(a = () => new.target){ this.t = a() === F } new F().t",
            "true",
        ),
        (
            "class C { constructor(){ this.g = () => new.target } } class D extends C {} \
             new D().g() === D",
            "true",
        ),
        (
            "function F(){ this.t = eval('new.target') === F } new F().t",
            "true",
        ),
        (
            "function F(){ this.t = (() => eval('new.target'))() === F } new F().t",
            "true",
        ),
        (
            "function F(){ this.t = eval('() => new.target')() === F } new F().t",
            "true",
        ),
        (
            "function F(){ this.t = eval(\"eval('new.target')\") === F } new F().t",
            "true",
        ),
        ("(function(){ return eval('new.target') })()", "undefined"),
        ("new.target", "SyntaxError"),
        ("() => new.target", "SyntaxError"),
        ("(() => eval('new.target'))()", "SyntaxError"),
        (
            "(function(){ return (0, eval)('new.target') })()",
            "SyntaxError",
        ),
    ]);
}

#[test]
fn class_initializers_have_their_own_new_target() {
    check(&[
        (
            "function F(){ class C { x = new.target; y = () => new.target; z = eval('new.target'); \
             static s = (() => new.target)() } const c = new C(); \
             this.t = [c.x, c.y(), c.z, C.s, new.target === F].join() } new F().t",
            ",,,,true",
        ),
        (
            "class C { static { globalThis.q = String(eval('new.target')) } } q",
            "undefined",
        ),
        (
            "function F(){ class C { [new.target === F ? 'a' : 'b'] = 1 } \
             this.t = Object.keys(new C()).join() } new F().t",
            "a",
        ),
    ]);
}

#[test]
fn class_initializers_reject_arguments() {
    check(&[
        ("class C { x = arguments }", "SyntaxError"),
        ("class C { x = () => typeof arguments }", "SyntaxError"),
        ("class C { x = { arguments } }", "SyntaxError"),
        ("class C { x = class { [arguments] = 1 } }", "SyntaxError"),
        ("class C { static { (() => arguments) } }", "SyntaxError"),
        (
            "class C { x = function(){ return arguments.length } } new C().x(1)",
            "1",
        ),
        ("class C { x = { arguments: 3 }.arguments } new C().x", "3"),
        (
            "(function(){ class C { [arguments[0]] = 1 } return Object.keys(new C()).join() })('k')",
            "k",
        ),
        (
            "var r = 0; class C { x = eval('r = 1; () => arguments') } \
             try { new C() } catch (e) { e.name + r }",
            "SyntaxError0",
        ),
        (
            "class C { x = () => eval('arguments') } new C().x()",
            "SyntaxError",
        ),
        ("class C { static { eval('arguments') } }", "SyntaxError"),
        (
            "class C { x = eval('(function(){ return arguments.length })(1, 2)') } new C().x",
            "2",
        ),
        (
            "(function(){ class C { x = (0, eval)('typeof arguments') } return new C().x })()",
            "undefined",
        ),
    ]);
}

#[test]
fn locals_do_not_overwrite_extra_arguments() {
    check(&[
        (
            "(function(){ const f = () => x + y; try { f() } catch (e) {} let x = 1, y = 2; \
             return [].join.call(arguments) })(7, 8, 9)",
            "7,8,9",
        ),
        (
            "(function(){ (() => new.target)(); return [].join.call(arguments) })(7, 8, 9)",
            "7,8,9",
        ),
        (
            "(function(a, ...rest){ (() => new.target)(); return rest.join() })(7, 8, 9)",
            "8,9",
        ),
    ]);
}
