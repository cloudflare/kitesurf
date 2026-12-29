// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `new` with a class expression callee and private members.

use alloc::format;
use alloc::string::ToString;

fn check(cases: &[(&str, &str)]) {
    for (script, expected) in cases {
        // The single-pass compiler rejects array spread, which selects the AST compiler.
        for prefix in ["", "[...[]]; "] {
            let source = format!("{prefix}{script}");
            let got = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
            assert_eq!(got, *expected, "{script}");
        }
    }
}

#[test]
fn new_class_expression_keeps_private_bindings_apart_from_the_call_window() {
    check(&[
        (
            r#"new (class{ #f(){} m(){return typeof this.#f} })().m()"#,
            "function",
        ),
        (r#"new (class{ #f=1; m(){return this.#f} })().m()"#, "1"),
        (
            r#"var K=class{ #f(){} m(){return typeof this.#f} }; new K().m()"#,
            "function",
        ),
        (
            r#"var c=new (0,class{ #f(){} m(){return typeof this.#f} }); c.m()"#,
            "function",
        ),
        (
            r#"try { new (class{ static #f(){} m(){return typeof this.#f} })().m(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"class Base{m(){return 'pass'}}; class C extends Base{ [({toString(){return 'k'}})](){} #m(){return super.m()} m(){return this.#m()} }; new C().m()"#,
            "pass",
        ),
        (
            r#"Reflect.construct(class{ #f(){} m(){return typeof this.#f} },[]).m()"#,
            "function",
        ),
    ]);
}
