// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tagged template object caching, freezing, cooked/raw values, receiver, and construction.

use alloc::format;
use alloc::string::String;

use crate::compiler::bytecode::{ChunkBody, ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::compiler::{deserialize_chunk, instruction_words, serialize_chunk, verify_chunk};

fn eval(source: &str) -> String {
    super::eval_both(source)
}

fn template_body(chunks: &crate::compiler::bytecode::ChunkArena) -> &ChunkBody {
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = crate::value::ChunkId::new(raw);
        let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) else {
            continue;
        };
        let mut pc = 0usize;
        while pc < body.code.len() {
            let word = body.code[pc];
            if decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::GetTemplate as u8 {
                return body;
            }
            pc += instruction_words(word);
        }
    }
    panic!("GetTemplate body not found");
}

fn template_at(body: &ChunkBody) -> (usize, u32, u32) {
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::GetTemplate as u8 {
            return (pc, word, body.code[pc + 1]);
        }
        pc += instruction_words(word);
    }
    panic!("GetTemplate not found");
}

#[test]
fn tagged_template_rows() {
    let cases: &[(&str, &str)] = &[
        (
            r#"var p; function tag(x){ p = p || x; return p === x } function run(){ return tag`a` } run(); run()"#,
            "true",
        ),
        (
            r#"var p; function tag(x){ p = p ? p : x; return p === x } function run(){ return tag`a${1}b` } run(); run()"#,
            "true",
        ),
        (
            r#"var p; function tag(x){ p = p ? p : x; return p === x } tag`a${1}b`; tag`a${2}b`"#,
            "false",
        ),
        (
            r#"var p; function tag(x){ p = p || x; return p === x } function fac(){ return function(){ return tag`h` } } fac()(); fac()()"#,
            "true",
        ),
        (
            r#"var t; function tag(x){ t = x } tag`a${1}`; [Object.isFrozen(t), Object.isFrozen(t.raw), Object.getOwnPropertyDescriptor(t,"0").writable, Object.getOwnPropertyDescriptor(t,"length").writable, Object.getOwnPropertyDescriptor(t,"raw").configurable, Object.getOwnPropertyDescriptor(t.raw,"0").writable].join(",")"#,
            "true,true,false,false,false,false",
        ),
        (
            r#"var t; function tag(x){ t = x } tag`a`; t.p = 1; String(t.p) + ":" + String(t.raw.p)"#,
            "undefined:undefined",
        ),
        (
            r#"var t; function tag(x){ t = x } tag`a`; try { (function(){"use strict"; t.p = 1})(); "no" } catch(e){ e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"var r; function tag(x){ r = x } tag`\01`; String(r[0]) + ":" + r.raw[0]"#,
            "undefined:\\01",
        ),
        (
            r#"var ctx; var o = { f: function(){ ctx = this } }; o.f`x`; ctx === o"#,
            "true",
        ),
        (
            r#"var arg = null; function C(x){ arg = x } var t; var tag = function(x){ t = x; return C }; var inst = new tag`first`; (inst instanceof C) + ":" + t[0] + ":" + String(arg)"#,
            "true:first:undefined",
        ),
        (
            r#"var arg = null; function C(x){ arg = x } var tag = function(x){ return C }; var inst = new tag`f`("ctor"); (inst instanceof C) + ":" + arg"#,
            "true:ctor",
        ),
        (
            r#"var a, b; function tag(x){ if (!a) { a = x } else { b = x } } tag`a`; tag`b`; a === b"#,
            "false",
        ),
        (
            r#"var s; ((x) => { s = x })`\unicode`; String(s[0]) + ":" + s.raw[0]"#,
            "undefined:\\unicode",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn tagged_template_cache_slot_does_not_alias_undefined() {
    let cases: &[(&str, &str)] = &[
        (
            r#"function tag(s) { return s; } function f(d) { tag`x`; return d === void 0; } [f(), f(1)].join(",")"#,
            "true,false",
        ),
        (
            r#"function tag(s) { return s; } var first; function f(d) { var cur = tag`x`; var same = first === cur; if (first === void 0) first = cur; return [same, d === void 0, d !== void 0, void 0 === undefined, typeof void 0].join(","); } [f(), f()].join("|")"#,
            "false,true,false,true,undefined|true,true,false,true,undefined",
        ),
        (
            r#"function tag(s) { return s; } function f(d) { var a = tag`\unicode`; return [a[0] === undefined, a.raw[0], d === void 0].join(","); } f()"#,
            "true,\\unicode,true",
        ),
        (
            r#"function tag(s) { return s; } function f() { tag`x`; class C { static a; } return [C.a === undefined, typeof C.a].join(","); } f()"#,
            "true,undefined",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
    let mut pad = String::new();
    for index in 0..70 {
        if index > 0 {
            pad.push(',');
        }
        pad.push_str(&format!("\"s{index}\""));
    }
    let source = format!(
        "function tag(s) {{ return s; }} function f(d) {{ tag`x`; var pad = [{pad}]; var a = [pad]; return d === void 0; }} [f(), f(0)].join(\",\")"
    );
    assert_eq!(eval(&source), "true,false");
}

#[test]
fn tagged_template_cache_slot_is_empty_and_round_trips_swap() {
    let source = "function tag(s) { return s; } function f(d) { tag`x`; return d === void 0; }";
    let (chunks, _, _) = super::compile_source(source).expect("compile");
    let body = template_body(&chunks);
    verify_chunk(body).expect("verify");
    let (_pc, header, payload) = template_at(body);
    let first = ((payload & 0xFFFF) | (u32::from(decode_bx(header) >> 8) << 16)) as usize;
    assert!(body.consts[first].is_empty());
    let decoded = deserialize_chunk(&serialize_chunk(body)).expect("decode");
    verify_chunk(&decoded).expect("verify decoded");
    assert!(decoded.consts[first].is_empty());
    let bits = |consts: &[crate::value::Value]| {
        consts
            .iter()
            .map(|value| value.to_bits())
            .collect::<alloc::vec::Vec<_>>()
    };
    assert_eq!(bits(&decoded.consts), bits(&body.consts));
}
