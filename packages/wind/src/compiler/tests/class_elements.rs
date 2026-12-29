// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::{format, vec};
use alloc::string::ToString;

fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        let source = format!(
            "(() => {{ try {{ return String((() => {{ {body} }})()) }} catch (e) {{ return e.name }} }})()"
        );
        let got = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(got, *expected, "{body}");
    }
}

#[test]
fn a_class_sets_its_own_fields_when_its_parent_comes_from_another_script() {
    check(&[
        (
            "(0, eval)('globalThis.A = class { x = 1 }');
             (0, eval)('globalThis.B = class extends A { y = 2 }');
             return JSON.stringify(new B)",
            r#"{"x":1,"y":2}"#,
        ),
        (
            "class A { x = 1 } return JSON.stringify(Reflect.construct(A, [], Object))",
            r#"{"x":1}"#,
        ),
    ]);
}

const PARENT: &str = "class A { constructor(v) { this.a = v || 1; this.t = new.target.name } }";

fn check_super(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        check(&[(&format!("{PARENT} {body}"), expected)]);
    }
}

#[test]
fn arrows_and_direct_eval_may_call_the_parent_constructor() {
    check_super(&[
        (
            "class B extends A { x = 5; constructor() { (() => super())() } }
             const b = new B; return [b.x, b.t]",
            "5,B",
        ),
        (
            "class B extends A { x = 5; constructor() { eval('super(7)') } }
             const b = new B; return [b.x, b.a, b.t]",
            "5,7,B",
        ),
        (
            "class B extends A { constructor() { eval(\"eval('super(4)')\") } } return new B().a",
            "4",
        ),
        (
            "class B extends A { constructor() { eval('() => super(9)')() } } return new B().a",
            "9",
        ),
        // Another constructor runs between the arrow and the one it belongs to.
        (
            "class C { constructor(f) { f() } }
             class B extends A { constructor() { new C(() => super(3)) } }
             const b = new B; return [b.a, b.t]",
            "3,B",
        ),
        (
            "class B extends A { constructor() { super()?.toString() } } return new B().a",
            "1",
        ),
    ]);
}

#[test]
fn super_calls_elsewhere_fail() {
    check_super(&[
        (
            "class B extends A { constructor() { super(); this.m() } m() { eval('super()') } }
             new B",
            "SyntaxError",
        ),
        (
            "class B { constructor() { eval('super()') } } new B",
            "SyntaxError",
        ),
        (
            "class B extends A { x = eval('super()') } new B",
            "SyntaxError",
        ),
        ("(function () { eval('super()') })()", "SyntaxError"),
        (
            "class B extends A { constructor() { eval('super()'); eval('super()') } } new B",
            "ReferenceError",
        ),
        (
            "let late; class B extends A { constructor() { super(); late = () => super() } }
             new B; late()",
            "ReferenceError",
        ),
    ]);
}

#[test]
fn static_members_named_name_and_prototype() {
    check(&[
        (
            "let C = class C { static get name() { return 'own' } }; return C.name",
            "own",
        ),
        (
            "let C = class C { static name = 'own' }; return C.name",
            "own",
        ),
        ("let C = class C {}; return C.name", "C"),
        ("class C { static ['prototype']() {} }", "TypeError"),
        ("class C { static *['prototype']() {} }", "TypeError"),
        ("class C { static ['prototype'] = 1 }", "TypeError"),
        (
            "class C { ['prototype']() {} } return typeof new C().prototype",
            "function",
        ),
    ]);
}

#[test]
fn arguments_of_functions_with_defaults_and_patterns() {
    let kind = "const kind = (f) =>
        Object.getOwnPropertyDescriptor(f([1]), 'callee').get ? 'throws' : 'value';";
    check(&[
        (
            "function f(a = () => arguments) { var arguments; return [a() === arguments, arguments[1]] }
             return f(undefined, 2)",
            "true,2",
        ),
        (
            "function f(a = () => arguments) { var arguments = 3; return typeof a() + arguments }
             return f()",
            "object3",
        ),
        (
            &format!(
                "{kind} return [kind(function (a = 1) {{ return arguments }}),
                 kind(function ([a] = []) {{ return arguments }}),
                 kind(function (...a) {{ return arguments }}),
                 kind(function (a) {{ return arguments }})]"
            ),
            "throws,throws,throws,value",
        ),
    ]);
}

#[test]
fn a_sloppy_for_in_loop_runs_its_initializer_once() {
    check(&[
        (
            "const log = []; for (var a = (log.push('init'), 9) in {}) log.push(a);
             return [log, a]",
            "init,9",
        ),
        (
            "const log = []; for (var a = 9 in { x: 1, y: 2 }) log.push(a); return log",
            "x,y",
        ),
    ]);
}

#[test]
fn super_methods_take_more_arguments_than_there_are_registers() {
    let zeros = vec!["0"; 300].join(",");
    let class = format!(
        "class A {{ m() {{ return arguments.length + this.k }} }}
         class B extends A {{
             constructor() {{ super(); this.k = 1 }}
             a() {{ return super.m({zeros}) }} b() {{ return super['m']({zeros}) }}
         }}
         const b = new B; return [b.a(), b.b()].join()"
    );
    check(&[(class.as_str(), "301,301")]);
}

#[test]
fn a_parent_from_another_script_keeps_its_private_members() {
    let mut engine = crate::Engine::new().expect("engine");
    let parent = "class A { #n = 0; constructor() { this.#n = 1 } get n() { return this.#n } }";
    engine.eval_script(parent).expect("parent");
    let child = "class B extends A { last; constructor() { super() } } String(new B().n)";
    assert_eq!(engine.eval_script(child).expect("child"), "1");
}

#[test]
fn atom_key_const_ascii_non_ascii_and_surrogate_roundtrip() {
    let source = r#"
        class K {
          getWorldMatrix() { return 1; }
          café() { return 2; }
          "\uD800"() { return 3; }
        }
        const k = new K();
        const tag = "getWorldMatrix";
        [k[tag](), k.café(), k["\uD800"](), k.café.name,
         k["\uD800"].name.charCodeAt(0)].join(",")
    "#;
    assert_eq!(
        crate::eval_fresh(source).expect("atom key constants"),
        "1,2,3,café,55296"
    );
}
