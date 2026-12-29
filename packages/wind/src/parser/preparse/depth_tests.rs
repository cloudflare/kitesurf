// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deep-input tests for the zero-AST preparser and its stack budget guards.
//! Every test runs on a 4 MiB thread stack so native frames match the compiler limits suite.

use std::thread;
use alloc::format;
use alloc::string::String;

use crate::atom::AtomTable;
use crate::error::ErrorKind;
use crate::parser::ast::{FunctionAst, LazyBits, Program};
use crate::parser::parse_script_with_lazy;
use crate::Engine;

const DEEP_STACK: usize = 4 * 1024 * 1024;
const PREAMBLE: &str = "function C() { return C; } function f(x) { return x; }";

fn run_deep<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    thread::Builder::new()
        .stack_size(DEEP_STACK)
        .spawn(f)
        .expect("spawn deep thread")
        .join()
        .expect("deep thread panicked")
}

fn parse_lazy(source: &str, min_bytes: u32) -> Result<(Program, AtomTable), crate::error::JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_script_with_lazy(source, &mut atoms, false, true, min_bytes)?;
    Ok((program, atoms))
}

fn forced_engine() -> Engine {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    engine
}

fn lazy_engine_256() -> Engine {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    engine
}

fn named_function<'a>(program: &'a Program, atoms: &AtomTable, name: &str) -> &'a FunctionAst {
    program
        .arena
        .functions
        .iter()
        .find(|f| f.name.and_then(|a| atoms.resolve(a)) == Some(name))
        .unwrap_or_else(|| panic!("missing function {name}"))
}

fn wrap_only(body: &str) -> String {
    format!("{PREAMBLE}function wrap() {{ {body} }}")
}

type BodyFn = fn(usize) -> String;

struct Shape {
    name: &'static str,
    working_depth: usize,
    expected: &'static str,
    body: BodyFn,
}

fn shapes() -> [Shape; 14] {
    [
        Shape {
            name: "parens",
            working_depth: 509,
            expected: "1",
            body: |d| format!("return {}1{};", "(".repeat(d), ")".repeat(d)),
        },
        Shape {
            name: "arrays",
            working_depth: 252,
            expected: "1",
            body: |d| format!("return {}1{}.length;", "[".repeat(d), "]".repeat(d)),
        },
        Shape {
            name: "objects",
            working_depth: 251,
            expected: "true",
            body: |d| {
                format!(
                    "return {}1{}.a.a !== undefined;",
                    "({a:".repeat(d),
                    "})".repeat(d)
                )
            },
        },
        Shape {
            name: "blocks",
            working_depth: 659,
            expected: "1",
            body: |d| format!("{}return 1;{}", "{".repeat(d), "}".repeat(d)),
        },
        Shape {
            name: "functions",
            working_depth: 158,
            expected: "1",
            body: |d| {
                format!(
                    "return {}1{};",
                    "(function(){return ".repeat(d),
                    "})()".repeat(d)
                )
            },
        },
        Shape {
            name: "arrows",
            working_depth: 221,
            expected: "1",
            body: |d| format!("return {}1{};", "(()=>".repeat(d), ")()".repeat(d)),
        },
        Shape {
            name: "classes",
            working_depth: 250,
            expected: "function",
            body: |d| {
                format!(
                    "return typeof ({}Object{});",
                    "(class extends ".repeat(d),
                    " {})".repeat(d)
                )
            },
        },
        Shape {
            name: "unary",
            working_depth: 1_024,
            expected: "true",
            body: |d| format!("return {}1;", "!".repeat(d)),
        },
        Shape {
            name: "new",
            working_depth: 253,
            expected: "function",
            body: |d| format!("return typeof ({}C());", "new ".repeat(d)),
        },
        Shape {
            name: "templates",
            working_depth: 107,
            expected: "1",
            body: |d| format!("return {}1{};", "`${".repeat(d), "}`".repeat(d)),
        },
        Shape {
            name: "ifs",
            working_depth: 406,
            expected: "1",
            body: |d| format!("{}return 1;{}", "if (1) {".repeat(d), "}".repeat(d)),
        },
        Shape {
            name: "loops",
            working_depth: 356,
            expected: "1",
            body: |d| {
                format!(
                    "var out = 0; {}out = 1;{} return out;",
                    "for (;;) {".repeat(d),
                    "break;}".repeat(d)
                )
            },
        },
        Shape {
            name: "destr",
            working_depth: 9,
            expected: "7",
            body: |d| {
                format!(
                    "function g({}x{}) {{ return x; }} return g({}7{});",
                    "[".repeat(d),
                    "]".repeat(d),
                    "[".repeat(d),
                    "]".repeat(d)
                )
            },
        },
        Shape {
            name: "calls",
            working_depth: 126,
            expected: "1",
            body: |d| format!("return {}1{};", "f(".repeat(d), ")".repeat(d)),
        },
    ]
}

#[test]
fn preparse_deep_nesting_matches_limit() {
    run_deep(|| {
        let deep = format!(
            "function f() {{ return {}1{}; }}",
            "(".repeat(8000),
            ")".repeat(8000)
        );
        let err = parse_lazy(&deep, 1).expect_err("deep nesting must fail");
        assert_eq!(
            err.message.as_str(),
            "Maximum parser nesting depth exceeded"
        );
    });
}

#[test]
fn preparse_all_14_shapes_match_full_parser() {
    run_deep(|| {
        let mut eager = Engine::new().expect("eager");
        let mut forced = forced_engine();
        for shape in shapes() {
            let body = (shape.body)(shape.working_depth);
            let wrap_src = wrap_only(&body);
            let (program, atoms) = parse_lazy(&wrap_src, 1).expect(shape.name);
            assert!(
                named_function(&program, &atoms, "wrap")
                    .lazy
                    .has(LazyBits::PREPARSED),
                "{}",
                shape.name
            );
            let call_src = format!("{wrap_src} wrap()");
            assert_eq!(
                eager.eval_script(&call_src).expect(shape.name),
                shape.expected,
                "eager {}",
                shape.name
            );
            assert_eq!(
                forced.eval_script(&call_src).expect(shape.name),
                shape.expected,
                "forced {}",
                shape.name
            );
            let deep_body = (shape.body)(8_000);
            let deep_src = wrap_only(&deep_body);
            if shape.name == "unary" {
                for engine in [&mut eager, &mut forced] {
                    assert_eq!(
                        engine
                            .eval_script(&format!("{deep_src} wrap()"))
                            .expect(shape.name),
                        shape.expected,
                        "deep {}",
                        shape.name
                    );
                }
                continue;
            }
            let full_err = parse_lazy(&deep_src, 0).expect_err(shape.name);
            let prep_err = parse_lazy(&deep_src, 1).expect_err(shape.name);
            assert_eq!(full_err.kind, ErrorKind::SyntaxError, "{}", shape.name);
            assert_eq!(prep_err.kind, ErrorKind::SyntaxError, "{}", shape.name);
            assert_eq!(
                full_err.message, "Maximum parser nesting depth exceeded",
                "{}",
                shape.name
            );
            assert_eq!(
                prep_err.message, "Maximum parser nesting depth exceeded",
                "{}",
                shape.name
            );
        }
    });
}

#[test]
fn preparse_light_function_does_not_disable_probes_for_later_arrows() {
    run_deep(|| {
        let arrows = format!("{}1{}", "(()=>".repeat(8_000), ")()".repeat(8_000));
        let src = format!(
            "function light() {{ return {}1{}; }} if (0) {{ {}; }}",
            "(".repeat(509),
            ")".repeat(509),
            arrows
        );
        for min in [0, 1] {
            let err = parse_lazy(&src, min).expect_err("deep arrows");
            assert_eq!(err.kind, ErrorKind::SyntaxError);
            assert_eq!(err.message, "Maximum parser nesting depth exceeded");
        }
        let ok_arrows = format!("{}1{}", "(()=>".repeat(221), ")()".repeat(221));
        let ok_src = format!(
            "function light() {{ return {}1{}; }} function ok() {{ return {}; }} ok()",
            "(".repeat(509),
            ")".repeat(509),
            ok_arrows
        );
        let (program, atoms) = parse_lazy(&ok_src, 1).expect("light preparse");
        assert!(
            named_function(&program, &atoms, "light")
                .lazy
                .has(LazyBits::PREPARSED)
        );
        assert_eq!(
            Engine::new()
                .expect("engine")
                .eval_script(&ok_src)
                .expect("eager"),
            "1"
        );
        assert_eq!(forced_engine().eval_script(&ok_src).expect("forced"), "1");
    });
}

#[test]
fn preparse_depth_fallback_skips_nested_retries_and_keeps_siblings() {
    run_deep(|| {
        let deep = format!(
            "function f0() {{ function f1() {{ return {}1{}; }} }}",
            "(".repeat(8_000),
            ")".repeat(8_000)
        );
        for min in [0, 1] {
            let err = parse_lazy(&deep, min).expect_err("deep nested");
            assert_eq!(err.kind, ErrorKind::SyntaxError);
            assert_eq!(err.message, "Maximum parser nesting depth exceeded");
        }
        let nested_fns = format!(
            "{}return 1;{}",
            "function f0() { ".repeat(8_000),
            " }".repeat(8_000)
        );
        for min in [0, 1] {
            let err = parse_lazy(&nested_fns, min).expect_err("deep function declarations");
            assert_eq!(err.kind, ErrorKind::SyntaxError);
            assert_eq!(err.message, "Maximum parser nesting depth exceeded");
        }
        let siblings = "function a() { with (x) {} } function b() { let y = 1 + 2; return y; }";
        let (program, atoms) = parse_lazy(siblings, 1).expect("siblings");
        assert!(
            named_function(&program, &atoms, "b")
                .lazy
                .has(LazyBits::PREPARSED)
        );
    });
}

#[test]
fn preparse_unary_and_exp_chains_match_full_parser() {
    run_deep(|| {
        let unary_ok = format!("function f() {{ return {}1; }} f()", "!".repeat(5000));
        let (program, atoms) = parse_lazy(&unary_ok, 1).expect("unary ok");
        assert!(
            named_function(&program, &atoms, "f")
                .lazy
                .has(LazyBits::PREPARSED)
        );
        assert_eq!(
            forced_engine().eval_script(&unary_ok).expect("unary eval"),
            "true"
        );
        let exp_ok = format!("function f() {{ return {}1; }}", "1 ** ".repeat(5000));
        parse_lazy(&exp_ok, 0).expect("exp full");
        let (program, atoms) = parse_lazy(&exp_ok, 1).expect("exp preparse");
        assert!(
            named_function(&program, &atoms, "f")
                .lazy
                .has(LazyBits::PREPARSED)
        );
        let valid = [
            (
                "function f(x) { 'use strict'; return delete !x && delete x++; } f(1)",
                "true",
            ),
            ("function f(x) { return !++x; } f(0)", "false"),
        ];
        for (src, expected) in valid {
            assert_eq!(
                forced_engine().eval_script(src).expect("valid forced"),
                expected
            );
            assert_eq!(
                Engine::new()
                    .expect("engine")
                    .eval_script(src)
                    .expect("valid"),
                expected
            );
        }
        let invalid = [
            "function f(x) { return ++!x; }",
            "function f(x) { return ++x++; }",
            "function f(x) { 'use strict'; return delete x; }",
            "function f(x) { 'use strict'; return !delete x; }",
        ];
        for src in invalid {
            assert!(parse_lazy(src, 0).is_err(), "full should reject: {src}");
            assert!(parse_lazy(src, 1).is_err(), "preparse should reject: {src}");
        }
    });
}

#[test]
fn preparse_indirect_eval_and_first_call_with_50_nested_calls() {
    run_deep(|| {
        let setup = format!(
            "{PREAMBLE} var ev = eval; function deep(n, fn) {{ return n ? deep(n - 1, fn) : fn(); }}"
        );
        let mut eager = Engine::new().expect("eager");
        eager.eval_script(&setup).expect("eager setup");
        let mut lazy = lazy_engine_256();
        lazy.eval_script(&setup).expect("lazy setup");
        let pad = " ".repeat(8_200);
        for shape in shapes() {
            let eval_depth = match shape.name {
                "functions" | "arrows" => 80,
                _ => shape.working_depth,
            };
            let body = (shape.body)(eval_depth);
            let def = format!(
                "{pad}function wrap() {{ /* {} */ {body} }}",
                "p".repeat(260)
            );
            let script = format!("(0, ev)({def:?}); deep(50, wrap)");
            let eager_out = eager.eval_script(&script).expect(shape.name);
            let before = lazy.realm_mut().vm.lazy_run_stats().1;
            let lazy_out = lazy.eval_script(&script).expect(shape.name);
            assert!(
                lazy.realm_mut().vm.lazy_run_stats().1 > before,
                "{}",
                shape.name
            );
            assert_eq!(eager_out, shape.expected, "eager {}", shape.name);
            assert_eq!(lazy_out, shape.expected, "lazy {}", shape.name);
            let deep_body = (shape.body)(8_000);
            let deep_def = format!("{pad}function wrap() {{ {deep_body} }}");
            let deep_script = format!("deep(50, () => ev({deep_def:?}))");
            if shape.name == "unary" {
                assert_eq!(
                    eager.eval_script(&deep_script).expect(shape.name),
                    "undefined"
                );
                assert_eq!(
                    lazy.eval_script(&deep_script).expect(shape.name),
                    "undefined"
                );
                continue;
            }
            let eager_err = eager.eval_script(&deep_script).expect_err(shape.name);
            let lazy_err = lazy.eval_script(&deep_script).expect_err(shape.name);
            assert_eq!(eager_err.kind, lazy_err.kind, "{}", shape.name);
            assert_eq!(eager_err.message, lazy_err.message, "{}", shape.name);
            assert!(matches!(
                eager_err.kind,
                ErrorKind::SyntaxError | ErrorKind::RangeError
            ));
        }
    });
}

#[test]
fn preparse_nested_labels_across_functions_and_static_blocks() {
    run_deep(|| {
        let ok = "outer: function f() { function g() { outer: for (;;) break outer; return 1; } return g(); } f()";
        let (program, atoms) = parse_lazy(ok, 1).expect("labels");
        assert!(
            named_function(&program, &atoms, "f")
                .lazy
                .has(LazyBits::PREPARSED)
        );
        assert_eq!(forced_engine().eval_script(ok).expect("labels"), "1");
        let bad = "outer: function f() { function g() { break outer; } }";
        for min in [0, 1] {
            let err = parse_lazy(bad, min).expect_err("undefined label");
            assert_eq!(err.message, "Undefined label");
        }
        let static_ok = "outer: function f() { outer: for (;;) { class C { static { outer: for (;;) break outer; } } break outer; } return 1; } f()";
        let (program, atoms) = parse_lazy(static_ok, 1).expect("static labels");
        assert!(
            named_function(&program, &atoms, "f")
                .lazy
                .has(LazyBits::PREPARSED)
        );
        assert_eq!(
            forced_engine()
                .eval_script(static_ok)
                .expect("static labels"),
            "1"
        );
        let static_bad = "outer: function f() { class C { static { break outer; } } }";
        for min in [0, 1] {
            let err = parse_lazy(static_bad, min).expect_err("static undefined label");
            assert_eq!(err.message, "Undefined label");
        }
    });
}
