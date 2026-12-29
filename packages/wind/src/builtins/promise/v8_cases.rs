// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scripts that ran in V8 first. Promise order is hard to derive by hand, and a table that
//! was only checked against this engine would keep its mistakes.

mod async_code;
mod combinators;
mod order;
mod shape;
mod subclass;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

struct Case {
    name: &'static str,
    source: &'static str,
    expected: &'static str,
}

fn log_of(source: &str) -> String {
    let mut engine = crate::Engine::new().expect("engine");
    let script = format!("var log = [];{source}");
    if let Err(error) = engine.eval_script(&script) {
        return format!("threw {error}");
    }
    engine.eval_script("log.join(' ')").expect("log")
}

fn check(cases: &[Case]) {
    let failures: Vec<String> = cases
        .iter()
        .map(|case| (case, log_of(case.source)))
        .filter(|(case, actual)| actual != case.expected)
        .map(|(case, actual)| {
            let Case { name, expected, .. } = case;
            format!("{name}\n  wind: {actual}\n  v8:   {expected}")
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn promise_jobs_run_in_the_order_of_v8() {
    check(order::CASES);
}

#[test]
fn promise_functions_and_objects_look_like_those_of_v8() {
    check(shape::CASES);
}

#[test]
fn promise_subclasses_and_species_match_v8() {
    check(subclass::CASES);
}

#[test]
fn promise_combinators_match_v8() {
    check(combinators::CASES);
}

#[test]
fn async_functions_and_generators_match_v8() {
    check(async_code::CASES);
}
