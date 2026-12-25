// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Skipped inner functions keep the rest list and the arguments object of the function around them.

const CASES: [(&str, &str); 14] = [
    (
        "(function (...v) { function next() { @ return v.length + ':' + v[1]; } show(next()); })(1, 2, 3);",
        "3:2",
    ),
    (
        "(function (...v) { function add() { @ v.push(9); return pad.length; } add(); show(v.length + ':' + v.join()); })(1, 2, 3);",
        "4:1,2,3,9",
    ),
    (
        "(function (...v) { later = () => { @ return v[1] + ':' + v.length; }; return v[0]; })(1, 2, 3); show(later());",
        "2:3",
    ),
    (
        "(function (...v) { class A { m() { @ return v.length; } get g() { @ return v[2]; } static s() { @ return v.join(); } } show(new A().m() + ':' + new A().g + ':' + A.s()); })(1, 2, 3);",
        "3:3:1,2,3",
    ),
    (
        "(function (...v) { var o = { m() { @ return v.length; }, ['k' + 1]() { @ return v[2]; }, get g() { @ return v[0]; } }; show(o.m() + ':' + o.k1() + ':' + o.g); })(1, 2, 3);",
        "3:3:1",
    ),
    (
        "(function (...v) { function deep() { @ return function () { @ return () => { @ return v.join('-'); }; }; } show(deep()()()); })(1, 2, 3);",
        "1-2-3",
    ),
    (
        "!function (...v) { function* all() { @ for (var i = 0; i < v.length; i++) yield v[i]; } show([...all()].join()); }(1, 2, 3);",
        "1,2,3",
    ),
    (
        "(function () { var f = () => { @ return arguments.length + ':' + arguments[1]; }; show(f()); })(4, 5, 6);",
        "3:5",
    ),
    (
        "(function () { later = () => { @ return arguments.length + ':' + arguments[1]; }; })(4, 5, 6); show(later());",
        "3:5",
    ),
    (
        "(function (a, b) { function set() { @ a = 42; return pad.length; } set(); show(arguments[0] + ':' + arguments.length); })(4, 5, 6);",
        "42:3",
    ),
    (
        "(function (a, b) { function get() { @ return a; } arguments[0] = 77; show(get() + ':' + a); })(4, 5, 6);",
        "77:77",
    ),
    (
        "(function (a, b) { var args = arguments; function set() { @ a = 43; return pad.length; } later = () => { set(); return args[0]; }; })(4, 5, 6); show(later());",
        "43",
    ),
    (
        "(function (...v) { later = { m() { @ return v.length; } }; })(1, 2, 3); show(later.m());",
        "3",
    ),
    (
        "(function (...v) { var o = { x: 'ok' }; function inner() { @ return this.x + ':' + arguments.length + ':' + v.length; } show(inner.call(o, 1, 2)); })(1, 2, 3);",
        "ok:2:3",
    ),
];

/// One script that is large enough for the preparser, with every case behind a catch of its own.
/// The expected values come from Chrome, and scripts below that size never showed the fault.
fn large_script() -> String {
    let body = format!("var pad = '{}';", "x".repeat(330));
    let mut script = " ".repeat(crate::parser::preparse::MIN_PREPARSE_SOURCE);
    script.push_str("var out = [], later; function show(text) { out.push(text); }\n");
    for (case, _) in CASES {
        let case = case.replace('@', &body);
        script.push_str(&format!("try {{ {case} }} catch (e) {{ show(e.name); }}\n"));
    }
    script.push_str("out.join('|')");
    script
}

fn expected() -> String {
    CASES.map(|(_, text)| text).join("|")
}

#[test]
fn skipped_functions_keep_the_rest_list_and_arguments_in_large_scripts() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    let script = large_script();
    assert_eq!(engine.eval_script(&script).expect("script"), expected());
    let wrapped = format!("(0, eval)({script:?})");
    assert_eq!(engine.eval_script(&wrapped).expect("eval"), expected());
}

#[test]
fn skipped_functions_keep_the_rest_list_and_arguments_when_compiled_late() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        engine.eval_script(&large_script()).expect("script"),
        expected()
    );
}
