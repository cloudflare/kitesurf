// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-iteration lexical environments for `for-in` and classic `for` loops.

use alloc::format;
use alloc::string::ToString;

use super::compile_source;
use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, ChunkBody, ExtOp, Opcode, decode_a, decode_op};

fn check(source: &str, expected: &str) {
    // The single-pass compiler rejects array spread, which selects the AST compiler.
    for prefix in ["", "[...[]]; "] {
        let script = format!("{prefix}{source}");
        let got = crate::eval_fresh(&script).unwrap_or_else(|error| error.to_string());
        assert_eq!(got, expected, "{source}");
    }
}

#[test]
fn for_in_has_a_fresh_binding_per_iteration() {
    let cases = [
        (
            r#"(function(){ var f={}; var o={a:1,b:1}; for (let k in o) f[k]=()=>k; return f.a()+","+f.b(); })()"#,
            "a,b",
        ),
        (
            r#"(function(){ var f=[]; for (let k in {a:1,b:2}) { f.push(()=>k); if (k==="a") continue; } return f.map(g=>g()).join(","); })()"#,
            "a,b",
        ),
        (
            r#"(function(){ var p1,p2; for (let k in {a:0,b:0}) { if (!p1) p1=()=>k; else p2=()=>k; } return [p1()!==p2(), (p1()==="a"||p1()==="b"), (p2()==="a"||p2()==="b")].join(","); })()"#,
            "true,true,true",
        ),
        (
            r#"(function(){ var p; for (let x in { i: p=function(){ return typeof x } }) ; try { p(); return "no" } catch(e) { return e.name; } })()"#,
            "ReferenceError",
        ),
        (
            r#"(function(){ try { for (let x in x) {} return "no" } catch(e) { return e.name; } })()"#,
            "ReferenceError",
        ),
        (
            r#"(function(){ var pD,pE,pB; var x='outside'; for (let [x, _ = pD = function(){ return x; }] in { i: pE = function(){ return typeof x; } }) pB = function(){ return x; }; var r1; try { pE(); r1 = "no" } catch(e) { r1 = e.name } return [r1, pD(), pB()].join(","); })()"#,
            "ReferenceError,i,i",
        ),
        (
            r#"(function(){ var o={a:[0], b:1, get c(){ return 2 }, set d(v) {}}; var f=[]; for (let p in o) f.push(()=>p); var r=[]; var n=0; for (let q in o) r.push(String(q===f[n]())); n++; return r.join(","); })()"#,
            "true,false,false,false",
        ),
    ];
    for (source, expected) in cases {
        check(source, expected);
    }
}

#[test]
fn a_body_that_ends_in_a_jump_target_still_closes_its_variables() {
    // An update that makes closures closes the variables of the round before it. A body whose end
    // is the target of a jump, or which is empty, has to reach that as well.
    for body in [
        "",
        "{ if (i > 9) f.pop() }",
        "{ if (i === 1) continue }",
        "{ while (0); }",
        "{ switch (i) { case 1: break } }",
        "{ i > 9 && f.pop() }",
    ] {
        for update in ["f.push(() => i), i++", "i = (f.push(() => i), i + 1)"] {
            let source = format!(
                "(function () {{ var f = []; for (let i = 0; i < 3; {update}) {body};
                 return f.map(g => g()).join() }})()"
            );
            check(&source, "1,2,3");
        }
    }
}

#[test]
fn classic_for_has_a_fresh_binding_per_iteration() {
    let cases = [
        (
            r#"(function(){ var f=[]; for (let i=0;i<5; f.push(function(){ return i; }), ++i) {} return f.map(g=>g()).join(","); })()"#,
            "1,2,3,4,5",
        ),
        (
            r#"(function(){ var pb,pt,pbody,pi,run=true; for (let x="outside", _=pb=function(){return x}; run && (x="inside", pt=function(){return x}); pi=function(){return x}) { pbody=function(){return x}; run=false; } return [pb(),pt(),pbody(),pi()].join(","); })()"#,
            "outside,inside,inside,inside",
        ),
        (
            r#"(function(){ var f=[]; for (let i=0;i<3; i++) f.push(()=>i); return f.map(g=>g()).join(","); })()"#,
            "0,1,2",
        ),
        (
            r#"(function(){ var f=[]; for (let i=0;i<3 && (f.push(()=>i), true); i++) {} return f.map(g=>g()).join(","); })()"#,
            "0,1,2",
        ),
        (
            r#"(function(){ var f=[]; for (let [i,j,k]=[0,1,2]; i<4; i++) f.push(()=>i); return f.map(g=>g()).join(","); })()"#,
            "0,1,2,3",
        ),
        (
            r#"(function(){ var save; for (let outer = (save=function(){return outer}); ; ) break; return save()===save; })()"#,
            "true",
        ),
        (
            r#"(function(){ var funcs=[]; for (let v=(funcs.push(function init(){return v}),0); v=(funcs.push(function test(){return v}),v+1); v=(funcs.push(function incr(){return v}),v+1)) { v=(funcs.push(function body(){return v}),v+1); if (funcs.length >= 9) break; } return funcs.map(function(f){return f();}).join(","); })()"#,
            "0,2,2,5,5,5,8,8,8",
        ),
    ];
    for (source, expected) in cases {
        check(source, expected);
    }
}

fn close_upvals(body: &ChunkBody) -> usize {
    let mut count = 0;
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::CloseUpvals as u8 {
            count += 1;
        }
        pc += if decode_op(word) == Opcode::Ext { 2 } else { 1 };
    }
    count
}

fn function_body<'a>(chunks: &'a ChunkArena, atoms: &AtomTable, name: &str) -> &'a ChunkBody {
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = crate::value::ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|c| c.as_resident())
            && atoms.resolve(body.name) == Some(name)
        {
            return body;
        }
    }
    panic!("chunk {name} not found");
}

#[test]
fn uncaptured_loop_heads_emit_no_extra_instructions() {
    let cases = [
        "function f(o,n){ var s=0; for (let k in o) s+=n; return s; } f({a:1},2);",
        "function f(n){ var s=0; for (let i=0;i<3;i++) s+=i; return s; } f(3);",
        "function f(n){ var s=0; for (let i=0;i<3;i++) { let g=()=>n; s+=g(); } return s; } f(3);",
    ];
    for source in cases {
        let (chunks, atoms, _) = compile_source(source).expect("compile");
        let body = function_body(&chunks, &atoms, "f");
        assert_eq!(close_upvals(body), 0, "{source}");
    }
    // Compare against the same loops written with `var` heads: the let-only machinery
    // (TDZ flag, initializer close, per-iteration closes) must add no instructions.
    let pairs = [
        ("for (let k in o) s++;", "for (var k in o) s++;"),
        ("for (let i=0;i<3;i++) s++;", "for (var i=0;i<3;i++) s++;"),
    ];
    for (lett, var) in pairs {
        let a = format!("function f(o){{ var s=0; {lett} return s; }} f({{a:1}});");
        let b = format!("function f(o){{ var s=0; {var} return s; }} f({{a:1}});");
        let (ca, aa, _) = compile_source(&a).expect("compile");
        let (cb, ab, _) = compile_source(&b).expect("compile");
        assert!(
            function_body(&ca, &aa, "f").code.len() <= function_body(&cb, &ab, "f").code.len(),
            "{lett}"
        );
    }
}
