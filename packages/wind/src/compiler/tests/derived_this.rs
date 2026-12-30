// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Derived constructor `this` initialization checks.

use alloc::format;
use alloc::string::ToString;

use super::compile_source;
use crate::compiler::bytecode::{ExtOp, Opcode, decode_a, decode_op};
use crate::compiler::lazy_store::LazyPolicy;
use crate::realm::RealmOptions;

fn check_tdz_checks(source: &str) -> usize {
    let (chunks, _, _) = compile_source(source).expect("compile");
    let mut count = 0;
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let Some(body) = chunks
            .get(crate::value::ChunkId::new(raw))
            .and_then(|chunk| chunk.as_resident())
        else {
            continue;
        };
        let mut pc = 0;
        while pc < body.code.len() {
            let word = body.code[pc];
            if decode_op(word) == Opcode::Ext {
                if decode_a(word) == ExtOp::CheckTdz as u8 {
                    count += 1;
                }
                pc += 2;
            } else {
                pc += 1;
            }
        }
    }
    count
}

#[test]
fn initialized_this_emits_no_check() {
    assert_eq!(
        check_tdz_checks("class A { constructor(){ this.x = 1 } }"),
        0
    );
    assert_eq!(
        check_tdz_checks("class B{}; class C extends B { constructor(){ super(); this.x = 1 } }"),
        0
    );
    assert_eq!(
        check_tdz_checks(
            "class B{}; class C extends B { constructor(a = 1){ super(a); this.x = 1 } }"
        ),
        0
    );
    assert!(
        check_tdz_checks("class B{}; class C extends B { constructor(){ this.x = 1; super() } }")
            > 0
    );
    assert!(
        check_tdz_checks(
            "class B{}; class C extends B { constructor(c){ if (c) super(); this.x = 1 } }"
        ) > 0
    );
}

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
fn derived_constructor_this_requires_super() {
    check(&[
        (
            r#"try { class B{}; class C extends B { constructor(){ this.x } }; new C(); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            r#"try { class B{}; class C extends B { constructor(){ super(this) } }; new C(); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            r#"try { class B{}; class C extends B { constructor(){ super(); super(); } }; new C(); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            r#"try { class B extends null { constructor(){ this; } }; new B(); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            r#"try { class B{}; class C extends B { constructor(){ return } }; new C(); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            r#"try { class B{}; class C extends B { constructor(){ return 1 } }; new C(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
    ]);
}

#[test]
fn derived_constructor_this_after_super_works() {
    check(&[
        (
            r#"try { class B{}; class C extends B { constructor(){ super(); this.v=7; return 1 } }; new C(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"class B{}; class C extends B { constructor(){ super(); this.x=3 } }; new C().x"#,
            "3",
        ),
        (r#"class A { constructor(){ this.x=1 } }; new A().x"#, "1"),
        (
            r#"try { class B{}; class C extends B { constructor(){ var g=()=>this; g(); super(); } }; new C(); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            r#"class B{}; class C extends B { constructor(){ var g=()=>this; super(); this.ok = g()===this } }; new C().ok"#,
            "true",
        ),
    ]);
}

#[test]
fn super_call_order_and_receiver_checks() {
    check(&[
        (
            r#"var out=""; var f=0,b=0; function fn(){f++;return 1}; class B{constructor(){b++}}; class C extends B{constructor(){ var ex=null; b=0; f=0; try { super(fn(), super()); } catch(e){ ex=e; } out = ex.constructor.name+":"+f+":"+b; }}; try { new C(); } catch(e) { out = "threw " + e.constructor.name } out"#,
            "ReferenceError:1:2",
        ),
        (
            r#"var out=""; var f=0,b=0; function fn(){f++;return 1}; class B{constructor(){b++}}; class C extends B{constructor(){ var ex=null; b=0; f=0; try { super(super(), fn()); } catch(e){ ex=e; } out = ex.constructor.name+":"+f+":"+b; }}; try { new C(); } catch(e) { out = "threw " + e.constructor.name } out"#,
            "ReferenceError:1:2",
        ),
        (
            r#"var out=""; class B{}; class C extends B { constructor(){ var ex; try { super.m() } catch(e){ ex=e } super(); out = ex.constructor.name; } }; new C(); out"#,
            "ReferenceError",
        ),
    ]);
}

#[test]
fn direct_eval_checks_uninitialized_this_before_super() {
    check(&[
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("this") } catch(e) { r = e.name + ":" + e.message } super(); } }; new C(); r"#,
            "ReferenceError:Must call super constructor in derived class before accessing 'this' or returning from derived constructor",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("typeof this") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("this.x") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("this.x = 1") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("var t = this") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("super.x") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("super[0]") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("super.x = 1") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("super.x++") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("delete super.x") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { (() => eval("this"))() } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("(() => this)()") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("eval('this')") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("eval('typeof this')") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ const f = eval("() => this"); var a; try { f() } catch(e) { a = e.name } super(); r = a + "," + (f() === this); } }; new C(); r"#,
            "ReferenceError,true",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ const f = eval("() => eval('this')"); var a; try { f() } catch(e) { a = e.name } super(); r = a + "," + (f() === this); } }; new C(); r"#,
            "ReferenceError,true",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ r = String(eval("super(); this") === this); } }; new C(); r"#,
            "true",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ super(); r = String(eval("this") === this); } }; new C(); r"#,
            "true",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(a = eval("this")){ super(); } }; try { new C() } catch(e) { r = e.name } r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(a = (() => eval("this"))()){ super(); } }; try { new C() } catch(e) { r = e.name } r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ r = String(eval("function f(){ return this }; f()")); super(); } }; new C(); r"#,
            "undefined",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ r = String(eval("(function(){ return eval('this') })()")); super(); } }; new C(); r"#,
            "undefined",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ r = String((function(){ return eval('this') })()); super(); } }; new C(); r"#,
            "undefined",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ r = String((0, eval)("this") === globalThis); super(); } }; new C(); r"#,
            "true",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ try { eval("class D extends (this, B) {}") } catch(e) { r = e.name } super(); } }; new C(); r"#,
            "ReferenceError",
        ),
        (
            r#"var f, r; class B{}; class C extends B { constructor(){ f = () => eval("this"); return {}; } }; new C(); try { f() } catch(e) { r = e.name } r"#,
            "ReferenceError",
        ),
        (
            r#"var f, r; class B{}; class C extends B { constructor(){ f = eval("() => this"); return {}; } }; new C(); try { f() } catch(e) { r = e.name } r"#,
            "ReferenceError",
        ),
    ]);
}

#[test]
fn super_arg_conditional_super_preserves_this_check() {
    check(&[
        (
            r#"var r; class B{}; class C extends B { constructor(){ super(false && super(), this); } }; try { new C() } catch(e) { r = e.name } r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ super(false ? super() : this); } }; try { new C() } catch(e) { r = e.name } r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ super(false && super(), eval("this")); } }; try { new C() } catch(e) { r = e.name } r"#,
            "ReferenceError",
        ),
        (
            r#"var r; class B{}; class C extends B { constructor(){ super(true ? super() : 0, this); } }; try { new C() } catch(e) { r = e.name } r"#,
            "ReferenceError",
        ),
    ]);
}

#[test]
fn lazy_arrow_in_direct_eval_checks_uninitialized_this() {
    let pad = "/* pad */ ".repeat(600);
    let eval_source = format!("const f = () => {{ {pad}return this; }}; f");
    let source = format!(
        r#"var r; class B{{}}; class C extends B {{ constructor(){{ const f = eval({eval_source:?}); var a; try {{ f() }} catch(e) {{ a = e.name }} super(); r = a + "," + (f() === this); }} }}; new C(); r"#
    );
    let options = RealmOptions {
        lazy: LazyPolicy {
            min_bytes: 0,
            force: true,
        },
        ..RealmOptions::default()
    };
    let got =
        crate::eval_fresh_with_options(&source, options).unwrap_or_else(|error| error.to_string());
    assert_eq!(got, "ReferenceError,true");
}
