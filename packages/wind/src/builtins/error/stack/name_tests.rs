// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time inferred function names in stack text and CallSite objects.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;

use crate::Engine;
use crate::value::Value;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn label_from_stack(text: &str) -> String {
    let line = text.split('\n').nth(1).unwrap_or("").trim();
    let label = line.strip_prefix("at ").unwrap_or(line);
    if let Some((before, _)) = label.split_once(" (") {
        return before.to_owned();
    }
    let mut parts = label.rsplitn(3, ':');
    let _column = parts.next();
    let _line = parts.next();
    parts.next().unwrap_or(label).to_owned()
}

fn label_with(engine: &mut Engine, body: &str) -> String {
    let source = format!(
        r#"(function () {{
            try {{
                {body}
            }} catch (e) {{
                var line = String(e.stack).split('\n')[1].trim();
                var p = line.indexOf(' (');
                if (p >= 0) return line.slice(3, p);
                return line.slice(3).replace(/:\d+:\d+$/, '');
            }}
            return 'NOERR';
        }})()"#
    );
    engine
        .eval_script(&source)
        .unwrap_or_else(|error| panic!("{body}: {error}"))
}

fn assert_cases(cases: &[(&str, &str)]) {
    for lazy in [false, true] {
        let mut engine = Engine::new().expect("engine");
        if lazy {
            engine.realm_mut().vm.enable_lazy_compilation_forced();
        }
        for (body, expected) in cases {
            assert_eq!(
                label_with(&mut engine, body),
                *expected,
                "lazy={lazy}: {body}"
            );
        }
    }
}

fn async_label(lazy: bool) -> String {
    let mut engine = Engine::new().expect("engine");
    if lazy {
        engine.realm_mut().vm.enable_lazy_compilation_forced();
    }
    engine
        .eval_script(
            "var saved; const af = async () => { null.x }; \
             af().catch(function (e) { saved = e }); 0",
        )
        .expect("async setup");
    engine
        .eval_script(
            "var line = String(saved.stack).split('\\n')[1].trim(); \
             var p = line.indexOf(' ('); \
             p >= 0 ? line.slice(3, p) : line.slice(3).replace(/:\\d+:\\d+$/, '')",
        )
        .expect("async label")
}

fn module_label(source: &str, construct: bool) -> String {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let program = crate::parser::parse_module(source, &mut vm.atoms).expect("parse module");
    let chunk = vm.compile_module(&program).expect("compile module");
    vm.execute_chunk(chunk, Value::UNDEFINED, &[], &mut crate::DefaultHost)
        .expect("execute module");
    let atom = vm.atoms.intern("*default*");
    let default = vm
        .global_binding(atom)
        .map(|binding| binding.value)
        .expect("default binding");
    let result = if construct {
        vm.construct_value_with_target(&mut crate::DefaultHost, default, &[], default)
    } else {
        vm.call_value(default, Value::UNDEFINED, &[], &mut crate::DefaultHost)
    };
    let error = result.expect_err("expected default to throw");
    let value = crate::vm::caught_value(vm, &error);
    let id = value.as_object().expect("error object");
    let stack = super::read(vm, &mut crate::DefaultHost, id).expect("stack");
    let text = crate::builtins::to_text(vm, &mut crate::DefaultHost, stack).expect("text");
    label_from_stack(&text)
}

#[test]
fn inferred_assignment_and_default_names_match_chrome() {
    let cases: &[(&str, &str)] = &[
        ("const f = () => { null.x }; f()", "f"),
        ("let f = () => { null.x }; f()", "f"),
        ("var f = () => { null.x }; f()", "f"),
        ("var f = function() { null.x }; f()", "f"),
        ("let f; f = () => { null.x }; f()", "f"),
        ("let f; f ||= () => { null.x }; f()", "f"),
        ("let f; f ??= () => { null.x }; f()", "f"),
        ("let f = 1; f &&= () => { null.x }; f()", "f"),
        ("function p(x = () => { null.x }) { x() } p()", "x"),
        ("const { a = () => { null.x } } = {}; a()", "a"),
        ("const [a = () => { null.x }] = []; a()", "a"),
        ("let a; ({ a = () => { null.x } } = {}); a()", "a"),
        ("let a; [a = () => { null.x }] = []; a()", "a"),
        ("const g = function*() { null.x }; g().next()", "g"),
        ("function fn() { null.x } fn.bind(null)()", "fn"),
        ("const f = () => { null.x }; f.bind(null)()", "f"),
        ("var script = () => { null.x }; script()", "script"),
    ];
    assert_cases(cases);
    for lazy in [false, true] {
        assert_eq!(async_label(lazy), "af", "lazy={lazy}");
    }
    let source = r#"(function () {
        try {
            new Function("throw new Error('x')")();
        } catch (e) {
            return String(e.stack).split('\n')[1].trim();
        }
    })()"#;
    let line = eval(source);
    assert!(line.starts_with("at <anonymous>:"), "{line}");
}

#[test]
fn object_literal_class_and_export_default_names_match_chrome() {
    let cases: &[(&str, &str)] = &[
        (
            "const o = { k: () => { null.x } }; const fn = o.k; fn()",
            "k",
        ),
        (
            "const o = { 7: () => { null.x } }; const fn = o[7]; fn()",
            "7",
        ),
        ("const o = { m() { null.x } }; const fn = o.m; fn()", "m"),
        ("const o = { get g() { null.x } }; o.g", "get g"),
        ("const o = { set s(v) { null.x } }; o.s = 1", "set s"),
        (
            "class C { f = () => { null.x }; } const fn = new C().f; fn()",
            "f",
        ),
        (
            "class C { static f = () => { null.x }; } const fn = C.f; fn()",
            "f",
        ),
        (
            "class C { #f = () => { null.x }; run() { const fn = this.#f; fn() } } \
             new C().run()",
            "#f",
        ),
        (
            "class C { static #f = () => { null.x }; \
             static run() { const fn = this.#f; fn() } } C.run()",
            "#f",
        ),
        ("class C { m() { null.x } } const fn = new C().m; fn()", "m"),
        (
            "class C { static sm() { null.x } } const fn = C.sm; fn()",
            "sm",
        ),
        ("class C { get g() { null.x } } new C().g", "get g"),
        ("class C { set s(v) { null.x } } new C().s = 1", "set s"),
        (
            "class C { #pm() { null.x } run() { this.#pm() } } new C().run()",
            "#pm",
        ),
        (
            "class C { static #spm() { null.x } static run() { this.#spm() } } \
             C.run()",
            "#spm",
        ),
        (
            "class C { get #pg() { null.x } run() { this.#pg } } new C().run()",
            "get #pg",
        ),
        (
            "class C { static name() { return 1 } #pm() { null.x } \
             run() { this.#pm() } } new C().run()",
            "#pm",
        ),
        (
            "class C { static name() { return 1 } get g() { null.x } } new C().g",
            "get g",
        ),
        (
            "class C { static name() { return 1 } set s(v) { null.x } } \
             new C().s = 1",
            "set s",
        ),
        (
            "class C { static name() { return 1 } m() { null.x } } \
             const fn = new C().m; fn()",
            "m",
        ),
        (
            "class C { static name() { return 1 } static sm() { null.x } } \
             const fn = C.sm; fn()",
            "sm",
        ),
        ("class X { constructor() { null.x } } new X()", "new X"),
        (
            "const X = class { constructor() { null.x } }; new X()",
            "new X",
        ),
        (
            "class A { constructor() { null.x } } class B extends A {} new B()",
            "new A",
        ),
        (
            "class C { static name() { return 1 } constructor() { null.x } } new C()",
            "new C",
        ),
        (
            "const X = class { static name() { return 2 } constructor() { null.x } }; \
             new X()",
            "new X",
        ),
    ];
    assert_cases(cases);
    assert_eq!(
        module_label("export default () => { null.x };", false),
        "default"
    );
    assert_eq!(
        module_label("export default function() { null.x }", false),
        "default"
    );
    assert_eq!(
        module_label("export default class { constructor() { null.x } }", true),
        "new default"
    );
}

#[test]
fn inferred_names_preserve_js_semantics_and_static_name() {
    let source = r#"(function () {
        const f = () => { null.x };
        let h = function() { 'use strict'; h = 2; return h };
        class C {
            static name() { return 1 }
            constructor() { null.x }
        }
        const X = class {
            static name() { return 2 }
            constructor() { null.x }
        };
        return [
            f.toString(),
            f.name,
            Object.prototype.hasOwnProperty.call(f, 'name'),
            h() === 2,
            typeof C.name,
            C.name.name,
            C.name(),
            typeof X.name,
            X.name.name,
            X.name()
        ].join('|');
    })()"#;
    assert_eq!(
        eval(source),
        "() => { null.x }|f|true|true|function|name|1|function|name|2"
    );
    assert_eq!(
        label_with(
            &mut Engine::new().expect("engine"),
            "class C { static name() { return 1 } constructor() { null.x } } new C()"
        ),
        "new C"
    );
    assert_eq!(
        label_with(
            &mut Engine::new().expect("engine"),
            "const X = class { static name() { return 2 } constructor() { null.x } }; new X()"
        ),
        "new X"
    );
}

#[test]
fn freed_inferred_chunk_keeps_name_after_gc() {
    let mut engine = Engine::new().expect("engine");
    let run = |engine: &mut Engine, source: &str| -> String {
        engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
    };
    run(
        &mut engine,
        "var saved; eval(\"const gone = () => { saved = new Error('m') }; gone()\"); 0",
    );
    let collect = |engine: &mut Engine| {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut crate::DefaultHost).chunks_freed
    };
    assert!(collect(&mut engine) > 0);
    run(
        &mut engine,
        "for (let i = 0; i < 50; i++) (0, eval)('(function other() {})()'); 0",
    );
    collect(&mut engine);
    let text = run(&mut engine, "saved.stack");
    assert!(text.contains("    at gone (<anonymous>:"), "{text}");
}
