// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Function.prototype.toString` returns the source text of user functions.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::compiler::lazy_store::LazyPolicy;
use crate::error::ErrorKind;
use crate::realm::RealmOptions;
use crate::value::Value;
use crate::{DefaultHost, Engine, Realm};

fn eval_lazy(source: &str) -> String {
    let options = RealmOptions {
        lazy: LazyPolicy {
            min_bytes: 0,
            force: true,
        },
        ..Default::default()
    };
    let mut engine = Engine::with_options(options).expect("engine");
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn eval_source_named_full(source: &str) -> String {
    let mut realm = Realm::new().expect("realm");
    realm.vm.enable_lazy_compilation(u32::MAX);
    let mut host = DefaultHost;
    let value: Value = realm
        .vm
        .eval_source_named(&mut host, source, None)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let id = value
        .as_string()
        .unwrap_or_else(|| panic!("{source}: result is not a string"));
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

fn check(source: &str, expected: &str) -> Result<(), String> {
    let eager =
        crate::eval_fresh(source).map_err(|error| format!("eval_fresh {source}: {error}"))?;
    if eager != expected {
        return Err(format!("eval_fresh {source}: {eager:?} != {expected:?}"));
    }
    let lazy = eval_lazy(source);
    if lazy != expected {
        return Err(format!("lazy {source}: {lazy:?} != {expected:?}"));
    }
    let full = eval_source_named_full(source);
    if full != expected {
        return Err(format!("full compiler {source}: {full:?} != {expected:?}"));
    }
    Ok(())
}

#[test]
fn function_to_string_returns_exact_source() {
    let rows: &[(&str, &str)] = &[
        (
            r#"function f(a){ return a; } f.toString()"#,
            "function f(a){ return a; }",
        ),
        (r#"(function(){}).toString()"#, "function(){}"),
        (
            r#"(function g(){return 1}).toString()"#,
            "function g(){return 1}",
        ),
        (r#"(()=>{}).toString()"#, "()=>{}"),
        (r#"(x=>x+1).toString()"#, "x=>x+1"),
        (r#"(async x=>x).toString()"#, "async x=>x"),
        (
            r#"(async function f(){ return 1 }).toString()"#,
            "async function f(){ return 1 }",
        ),
        (
            r#"(function* g(){ yield 1 }).toString()"#,
            "function* g(){ yield 1 }",
        ),
        (
            r#"(async function* g(){}).toString()"#,
            "async function* g(){}",
        ),
        (r#"({ m(){return 1} }).m.toString()"#, "m(){return 1}"),
        (r#"({ async m(){} }).m.toString()"#, "async m(){}"),
        (
            r#"Object.getOwnPropertyDescriptor({ get x(){return 1} }, "x").get.toString()"#,
            "get x(){return 1}",
        ),
        (
            r#"Object.getOwnPropertyDescriptor({ set x(v){} }, "x").set.toString()"#,
            "set x(v){}",
        ),
        (r#"({ *g(){} }).g.toString()"#, "*g(){}"),
        (
            r#"({ ["a"+"b"](){return 2} }).ab.toString()"#,
            r#"["a"+"b"](){return 2}"#,
        ),
        (r#"(class A {}).toString()"#, "class A {}"),
        (
            r#"(class A { constructor(){} }).toString()"#,
            "class A { constructor(){} }",
        ),
        (
            r#"(class A { x = 1; static y = function(){}; m = () => 2; }).toString()"#,
            "class A { x = 1; static y = function(){}; m = () => 2; }",
        ),
        (
            r#"(new (class A { f = function(){return 1} })).f.toString()"#,
            "function(){return 1}",
        ),
        (r#"(new (class A { f = ()=>1 })).f.toString()"#, "()=>1"),
        (r#"class A { static m(){} }; A.m.toString()"#, "m(){}"),
        (
            r#"Object.getOwnPropertyDescriptor(class A { static get x(){return 1} }, "x").get.toString()"#,
            "get x(){return 1}",
        ),
        (
            r#"class A { static async *m(){} }; A.m.toString()"#,
            "async *m(){}",
        ),
        (
            r#"class A { ["a"+"b"](){} }; A.prototype.ab.toString()"#,
            r#"["a"+"b"](){}"#,
        ),
        (
            "(function f(a, /*c*/ b) { // line\n return a+b }).toString()",
            "function f(a, /*c*/ b) { // line\n return a+b }",
        ),
        (
            "\"héllo 😀\"; function f(){return 1}; f.toString()",
            "function f(){return 1}",
        ),
        (
            "function f(){ /* é */ return \"😀\" }; f.toString()",
            "function f(){ /* é */ return \"😀\" }",
        ),
        (
            r#"new Function("a","b","return a").toString()"#,
            "function anonymous(a,b\n) {\nreturn a\n}",
        ),
        (
            r#"new Function("é","return é").toString()"#,
            "function anonymous(é\n) {\nreturn é\n}",
        ),
        (
            r#"eval("(function(){ eval(\"function e(){ return function(){ return 3 } }\"); return e(); })()").toString()"#,
            "function(){ return 3 }",
        ),
        (
            r#"(0,eval)("function f(){ return 7 }\rf; f").toString()"#,
            "function f(){ return 7 }",
        ),
        (
            r#"eval("(function(){ return eval(\"(()=>3)\") })()").toString()"#,
            "()=>3",
        ),
        (
            r#"new Function("return function inner(){ return 1 }")().toString()"#,
            "function inner(){ return 1 }",
        ),
        (
            r#"eval("function f() {\r return 1\r}\rf").toString()"#,
            "function f() {\r return 1\r}",
        ),
        (
            r#"class A { #m(){}; get m(){return this.#m} }; new A().m.toString()"#,
            "#m(){}",
        ),
        (
            r#"(function f(){}).bind(null).toString()"#,
            "function () { [native code] }",
        ),
        (r#"Array.toString()"#, "function Array() { [native code] }"),
        (
            r#"Function.prototype.toString.call(new Proxy(function(){return 1}, {}))"#,
            "function () { [native code] }",
        ),
        (
            r#"const o = { f(){ return 1 } }; String([1].map) + o.f"#,
            "function map() { [native code] }f(){ return 1 }",
        ),
        (
            r#"class B {} class A extends B { x = 1 } A.toString()"#,
            "class A extends B { x = 1 }",
        ),
        (
            r#"Object.getOwnPropertyDescriptor(class { static { } static get x(){ return 1 } }, 'x').get.toString()"#,
            "get x(){ return 1 }",
        ),
    ];
    let mut failures = Vec::new();
    for &(source, expected) in rows {
        if let Err(error) = check(source, expected) {
            failures.push(error);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn dynamic_function_source_is_bounded_and_charged() {
    let huge = "var s = 'a'.repeat(1048576); Function(...Array(65).fill(s))";
    let error = crate::eval_fresh(huge).expect_err("huge source must be rejected");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert!(
        error.message.contains("maximum length"),
        "{}",
        error.message
    );
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.fuel = 1;
    let source = format!("Function('{}')", "a".repeat(128));
    let error = engine
        .eval_script(&source)
        .expect_err("fuel must be charged");
    assert_eq!(
        error.message,
        crate::vm::FUEL_EXHAUSTED_MESSAGE,
        "{}",
        error.message
    );
}

#[test]
fn lazy_function_source_text_is_stable_across_first_call() {
    let pad = "/* pad */ ".repeat(55);
    let source = format!("function big() {{ {pad}return 1 }}");
    assert!(source.len() > 512);
    let script = format!(
        "{source} var before = big.toString(); big(); \
         before === big.toString() ? big.toString() : 'changed'"
    );
    if let Err(error) = check(&script, &source) {
        panic!("{error}");
    }
}
