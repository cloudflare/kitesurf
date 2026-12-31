// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parse- and compile-stage sibling depth tests across all four container shapes.
//! Each test runs on a 4 MiB stack so debug frames match the compiler limits suite.

use std::thread;
use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::AtomTable;
use crate::error::ErrorKind;
use crate::parser::ast::Program;
use crate::parser::parse_script_with_lazy;
use crate::Engine;

const DEEP_STACK: usize = 4 * 1024 * 1024;
const PREAMBLE: &str = "function C() { return C; } function f(x) { return x; }";
const EVAL_PAD: usize = 8_200;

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

fn lazy_engine_256() -> Engine {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    engine
}

fn setup_deep(engine: &mut Engine) {
    engine
        .eval_script("var ev = eval; function deep(n, fn) { return n ? deep(n - 1, fn) : fn(); }")
        .expect("deep setup");
}

fn eval_deep(
    engine: &mut Engine,
    source: &str,
    calls: usize,
) -> Result<String, crate::error::JsError> {
    let padded = format!("{}{source}", " ".repeat(EVAL_PAD));
    let script = format!("deep({calls}, () => ev({padded:?}))");
    engine.eval_script(&script)
}

fn assert_parse_limit(result: Result<(Program, AtomTable), crate::error::JsError>, label: &str) {
    let err = result.expect_err(label);
    assert!(
        matches!(err.kind, ErrorKind::SyntaxError | ErrorKind::RangeError),
        "{label}: {:?}",
        err.kind
    );
    assert_eq!(
        err.message, "Maximum parser nesting depth exceeded",
        "{label}"
    );
}

fn assert_eval_limit(result: Result<String, crate::error::JsError>, label: &str) {
    let err = result.expect_err(label);
    assert!(
        matches!(err.kind, ErrorKind::SyntaxError | ErrorKind::RangeError),
        "{label}: {:?}",
        err.kind
    );
    assert_eq!(
        err.message, "Maximum parser nesting depth exceeded",
        "{label}"
    );
}

fn parse_sources(
    light_expr: &str,
    heavy_expr: &str,
    heavy_stmt: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("array", format!("{PREAMBLE} [{light_expr}, {heavy_expr}];")),
        (
            "array-wrap",
            format!("{PREAMBLE} function wrap() {{ return [{light_expr}, {heavy_expr}]; }}"),
        ),
        ("call", format!("{PREAMBLE} f({light_expr}, {heavy_expr});")),
        (
            "call-wrap",
            format!("{PREAMBLE} function wrap() {{ return f({light_expr}, {heavy_expr}); }}"),
        ),
        (
            "fn-stmts",
            format!("{PREAMBLE} function wrap() {{ {light_expr}; {heavy_stmt} }}"),
        ),
        (
            "iife",
            format!(
                "{PREAMBLE} (function() {{ function a() {{ return {light_expr}; }} \
                 function b() {{ {heavy_stmt} }} }})();"
            ),
        ),
    ]
}

fn parse_heavy_forms() -> Vec<(&'static str, String, String)> {
    let d = 8_000;
    let arrows = format!("{}1{}", "(()=>".repeat(d), ")()".repeat(d));
    let functions = format!("{}1{}", "(function(){return ".repeat(d), "})()".repeat(d));
    let blocks = format!("{}1;{}", "{".repeat(d), "}".repeat(d));
    vec![
        ("arrows", arrows.clone(), format!("{arrows};")),
        ("functions", functions.clone(), format!("{functions};")),
        ("blocks", format!("function() {{ {blocks} }}"), blocks),
    ]
}

fn check_parse_source_limits(source: &str, label: &str, eager: &mut Engine, lazy: &mut Engine) {
    for min in [0, 1] {
        assert_parse_limit(parse_lazy(source, min), &format!("{label}/min{min}"));
    }
    for calls in [0, 50] {
        let eager_err = eval_deep(eager, source, calls);
        assert_eval_limit(eager_err, &format!("{label}/eager/{calls}"));
        let lazy_err = eval_deep(lazy, source, calls);
        assert_eval_limit(lazy_err, &format!("{label}/lazy/{calls}"));
    }
}

#[test]
fn parse_stage_light_then_heavy_siblings_all_containers() {
    run_deep(|| {
        let light = format!("{}1{}", "(".repeat(500), ")".repeat(500));
        for (label, source) in parse_sources(&light, "1", "1;") {
            for min in [0, 1] {
                parse_lazy(&source, min)
                    .unwrap_or_else(|err| panic!("light {label}/min{min}: {err:?}"));
            }
        }
        let light_1000 = format!("{}1{}", "(".repeat(1_000), ")".repeat(1_000));
        for (label, source) in parse_sources(&light_1000, "1", "1;") {
            if matches!(label, "fn-stmts" | "iife") {
                parse_lazy(&source, 1).unwrap_or_else(|err| panic!("light1000 {label}: {err:?}"));
            }
        }
        let mut eager = Engine::new().expect("eager");
        setup_deep(&mut eager);
        let mut lazy = lazy_engine_256();
        setup_deep(&mut lazy);
        for (heavy_name, heavy_expr, heavy_stmt) in parse_heavy_forms() {
            for (label, source) in parse_sources(&light, &heavy_expr, &heavy_stmt) {
                let name = format!("parse/{heavy_name}/{label}");
                check_parse_source_limits(&source, &name, &mut eager, &mut lazy);
            }
        }
    });
}

fn compile_sources(
    light_expr: &str,
    heavy_expr: &str,
    heavy_stmt: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("array", format!("{PREAMBLE} [{light_expr}, {heavy_expr}];")),
        ("call", format!("{PREAMBLE} f({light_expr}, {heavy_expr});")),
        (
            "wrap",
            format!("{PREAMBLE} function wrap() {{ {light_expr}; {heavy_stmt} }} wrap()"),
        ),
        (
            "iife-calls",
            format!(
                "{PREAMBLE} (function() {{ (function a() {{ return {light_expr}; }})(); \
                 (function b() {{ {heavy_stmt} }})(); }})()"
            ),
        ),
        (
            "iife-decls",
            format!(
                "{PREAMBLE} (function() {{ function a() {{ return {light_expr}; }} \
                 function b() {{ {heavy_stmt} }} return [a(), b()]; }})()"
            ),
        ),
    ]
}

fn compile_heavy_forms() -> Vec<(&'static str, String, String)> {
    let mut forms = Vec::new();
    for d in [300, 8_000] {
        let arrows = format!("{}1{}", "(()=>".repeat(d), ")()".repeat(d));
        forms.push((
            if d == 300 {
                "arrows-300"
            } else {
                "arrows-8000"
            },
            arrows.clone(),
            format!("{arrows};"),
        ));
        let functions = format!("{}1{}", "(function(){return ".repeat(d), "})()".repeat(d));
        forms.push((
            if d == 300 {
                "functions-300"
            } else {
                "functions-8000"
            },
            functions.clone(),
            format!("{functions};"),
        ));
    }
    for d in [1_200, 8_000] {
        let blocks = format!("{}1;{}", "{".repeat(d), "}".repeat(d));
        forms.push((
            if d == 1_200 {
                "blocks-1200"
            } else {
                "blocks-8000"
            },
            format!("(function() {{ {blocks} }})()"),
            blocks,
        ));
    }
    forms
}

fn check_compile_source_limits(source: &str, label: &str, eager: &mut Engine, lazy: &mut Engine) {
    for calls in [0, 50] {
        let eager_err = eval_deep(eager, source, calls);
        assert_eval_limit(eager_err, &format!("{label}/eager/{calls}"));
        let lazy_err = eval_deep(lazy, source, calls);
        assert_eval_limit(lazy_err, &format!("{label}/lazy/{calls}"));
    }
}

#[test]
fn compile_stage_light_then_heavy_siblings_all_containers() {
    run_deep(|| {
        let unary = format!("{}1", "!".repeat(1_024));
        let arrays = format!("{}1{}", "[".repeat(220), "]".repeat(220));
        let lights = [("unary", unary), ("arrays", arrays)];
        let mut eager = Engine::new().expect("eager");
        setup_deep(&mut eager);
        let mut lazy = lazy_engine_256();
        setup_deep(&mut lazy);
        for (light_name, light) in &lights {
            for (label, source) in compile_sources(light, "1", "1;") {
                let name = format!("light/{light_name}/{label}");
                eval_deep(&mut eager, &source, 0)
                    .unwrap_or_else(|err| panic!("eager {name}: {err:?}"));
                eval_deep(&mut lazy, &source, 0)
                    .unwrap_or_else(|err| panic!("lazy {name}: {err:?}"));
            }
            for (heavy_name, heavy_expr, heavy_stmt) in compile_heavy_forms() {
                for (label, source) in compile_sources(light, &heavy_expr, &heavy_stmt) {
                    let name = format!("compile/{light_name}/{heavy_name}/{label}");
                    check_compile_source_limits(&source, &name, &mut eager, &mut lazy);
                }
            }
        }
    });
}
