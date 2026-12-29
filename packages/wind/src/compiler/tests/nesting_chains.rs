// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deep conditional and else-if chains through the public engine, including lazy functions.

use std::thread;
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};

use crate::Engine;

const SMALL_STACK: usize = 1024 * 1024;
const CHAIN: usize = 15_000;

fn run_on_small_stack<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(f)
        .expect("spawn small stack thread")
        .join()
        .map_err(|_| "small stack thread panicked".to_owned())
}

fn run_script(source: String) -> Result<String, String> {
    run_on_small_stack(move || crate::eval_fresh(&source).map_err(|error| error.to_string()))?
}

fn run_lazy_script(source: String) -> Result<String, String> {
    run_on_small_stack(move || {
        let mut engine = Engine::new().map_err(|error| error.to_string())?;
        engine.realm_mut().vm.enable_lazy_compilation_forced();
        engine
            .eval_script(&source)
            .map_err(|error| error.to_string())
    })?
}

fn conditional_expr(count: usize) -> String {
    let mut out = String::new();
    for i in 0..count {
        out.push_str(&format!("x === {i} ? {i} : "));
    }
    out.push_str("-1");
    out
}

fn if_chain_body(count: usize) -> String {
    let mut out = String::from("if (x === 0) return 0;");
    for i in 1..count {
        out.push_str(&format!(" else if (x === {i}) return {i};"));
    }
    out.push_str(" else return -1;");
    out
}

fn conditional_scripts(prefix: &str, suffix: &str) -> String {
    format!(
        "{prefix}function f(x) {{ return {}; }} {suffix}",
        conditional_expr(CHAIN)
    )
}

fn if_chain_script(prefix: &str, suffix: &str) -> String {
    format!(
        "{prefix}function f(x) {{ {} }} {suffix}",
        if_chain_body(CHAIN)
    )
}

#[test]
fn conditional_chain_through_indirect_eval() {
    let mut source = String::from("(0,eval)(\"function f(x){ return ");
    source.push_str(&conditional_expr(CHAIN));
    source.push_str("; } f(14999)\")");
    assert_eq!(run_script(source), Ok("14999".to_owned()));
}

#[test]
fn else_if_chain_runs_without_crashing() {
    let source = format!("function f(x) {{ {} }} f(14999)", if_chain_body(CHAIN));
    assert_eq!(run_script(source), Ok("14999".to_owned()));
}

#[test]
fn chains_in_functions_compiled_later() {
    for source in [
        conditional_scripts("", "f(14999)"),
        if_chain_script("", "f(14999)"),
    ] {
        assert_eq!(run_lazy_script(source), Ok("14999".to_owned()));
    }
}

#[test]
fn chains_in_functions_that_use_arguments() {
    for source in [
        conditional_scripts("", "f(14999)").replace(
            "function f(x) {",
            "function f(x) { if (arguments.length !== 1) return -2;",
        ),
        if_chain_script("", "f(14999)").replace(
            "function f(x) {",
            "function f(x) { if (arguments.length !== 1) return -2;",
        ),
    ] {
        assert_eq!(run_script(source), Ok("14999".to_owned()));
    }
}

#[test]
fn chains_inside_generators() {
    for source in [
        conditional_scripts("", "f(14999).next().value").replace("function f(x)", "function* f(x)"),
        if_chain_script("", "f(14999).next().value").replace("function f(x)", "function* f(x)"),
    ] {
        assert_eq!(run_script(source), Ok("14999".to_owned()));
    }
}

#[test]
fn closure_control_reads_outer_variables_at_both_ends() {
    let mut chain = String::new();
    for i in 0..100 {
        chain.push_str(&format!("pick === {i} ? {i} : "));
    }
    chain.push_str("tail");
    let source = format!(
        "let pick = 3; let tail = 42; const closure = () => pick + ({chain}); \
         const a = closure(); pick = 100; const b = closure(); a + ',' + b"
    );
    assert_eq!(run_script(source.clone()), Ok("6,142".to_owned()));
    assert_eq!(run_lazy_script(source), Ok("6,142".to_owned()));
}
