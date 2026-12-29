// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Addition-chain lowering semantics, bytecode, and swap verification.
//! Cases cover coercion order, overflow, non-ASCII single characters, and window bounds.

use alloc::vec::Vec;

use crate::compiler::bytecode::{ChunkArena, ChunkBody, ExtOp, Opcode, decode_a, decode_op};
use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};

fn bodies(chunks: &ChunkArena) -> Vec<&ChunkBody> {
    let mut out = Vec::new();
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = crate::value::ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) {
            out.push(body);
        }
    }
    out
}

fn count_ext(chunks: &ChunkArena, wanted: ExtOp) -> usize {
    let mut count = 0;
    for body in bodies(chunks) {
        let mut pc = 0;
        while pc < body.code.len() {
            let word = body.code[pc];
            if decode_op(word) == Opcode::Ext && decode_a(word) == wanted as u8 {
                count += 1;
            }
            pc += if decode_op(word) == Opcode::Ext { 2 } else { 1 };
        }
    }
    count
}

#[test]
fn add_join_semantics_match_v8() {
    let cases = [
        (
            r#"(() => { const a = "Mon", b = 2007, c = "01"; return (b + "-" + c + "-" + c) + "|" + (a + ", January " + c + ", " + b + " 1:11:11 AM"); })()"#,
            "2007-01-01|Mon, January 01, 2007 1:11:11 AM",
        ),
        (
            r#"(() => { const o = { valueOf() { return 1; }, toString() { return "s"; } }; return [o + "a" + "b", "a" + o + "b", "a" + "b" + o].join(","); })()"#,
            "1ab,a1b,ab1",
        ),
        (
            r#"(() => { const d = new Date(0); return String((d + "a" + "b") === (String(d) + "ab")); })()"#,
            "true",
        ),
        (
            r#"(() => { const h = []; const o = { [Symbol.toPrimitive](k) { h.push(k); return k; } }; return (o + "-" + o) + ":" + h.join(","); })()"#,
            "default-default:default,default",
        ),
        (
            r#"(() => { const log = []; const a = { valueOf() { log.push("a"); return 1; } }; const b = { valueOf() { log.push("b"); return 2; } }; const d = () => { log.push("d"); return "D"; }; return (a + b + "c" + d()) + ":" + log.join(","); })()"#,
            "3cD:a,b,d",
        ),
        (
            r#"(() => { const ok = 1n + 2n + "a" + 3n; let err = ""; try { 1n + 2 + "a" + "b"; } catch (e) { err = e.name; } return ok + ":" + err; })()"#,
            "3a3:TypeError",
        ),
        (
            r#"(() => { let ran = false; const s = Symbol("s"); try { s + "a" + (ran = true); } catch (e) { return e.name + ":" + ran; } })()"#,
            "TypeError:false",
        ),
        (
            r#"(() => { let ran = false; const o = { valueOf() { throw new RangeError("boom"); } }; try { o + "a" + (ran = true); } catch (e) { return e.name + ":" + e.message + ":" + ran; } })()"#,
            "RangeError:boom:false",
        ),
        (
            r#"(() => { let x = 1; const o = { valueOf() { x = 2; return "O"; } }; const r1 = o + "a" + x; let y = 1; const o2 = { valueOf() { y = 2; return "P"; } }; function f() { return "b" + o2 + y; } return r1 + "," + f(); })()"#,
            "Oa2,bP2",
        ),
        (
            r#"(() => { const log = []; const a = { valueOf() { log.push("a"); return "A"; } }; const f = () => { log.push("f"); return "F"; }; return (a + `${f()}` + "z") + ":" + log.join(","); })()"#,
            "AFz:f,a",
        ),
        (
            r#"(() => { const log = []; const a = { valueOf() { log.push("a"); return "A"; } }; const b = { valueOf() { log.push("b"); return "B"; } }; return (a + (b + "c")) + ":" + log.join(","); })()"#,
            "ABc:b,a",
        ),
        (
            r#"(() => { let x = 1; const tag = () => ({ valueOf() { x = 2; return "T"; } }); return tag`hi` + "a" + x; })()"#,
            "Ta2",
        ),
        (
            r#"(() => { let s = ""; for (let i = 0; i < 400; i++) s = s + "ab" + "c"; return s.length + ":" + s.slice(0, 6) + ":" + s.slice(-6); })()"#,
            "1200:abcabc:abcabc",
        ),
        (
            r#"(() => { const a = "caf\u00e9", b = "\u{1f600}"; return (a + "-" + b + "!").length + ":" + (a + "-" + b + "!"); })()"#,
            "8:caf\u{e9}-\u{1f600}!",
        ),
        (
            r#"(() => { let r = ""; for (let i = 0; i < 3; i++) r += ("" + "a") + ("b" + "") + ("x" + "y"); return r; })()"#,
            "abxyabxyabxy",
        ),
        (
            r#"(() => { return 1.5 + "|" + true + "|" + null + "|" + undefined; })()"#,
            "1.5|true|null|undefined",
        ),
        (
            r#"(() => { let s = "a".repeat(1 << 20); for (let i = 0; i < 8; i++) s = s + s; try { return String((s + "x" + s).length); } catch (e) { return e.name; } })()"#,
            "RangeError",
        ),
    ];
    for (source, expected) in cases {
        let actual = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, expected, "{source}");
    }
}

#[test]
fn add_join_concat_keeps_non_ascii_single_characters() {
    let cases = [
        (
            r#"(() => { const a = "\u00e9", b = "\u00fc"; return (a + b) + ":" + (a + b).length; })()"#,
            "\u{e9}\u{fc}:2",
        ),
        (
            r#"(() => { const a = "\u0100", b = "\u0101"; return (a + b) + ":" + (a + b).length; })()"#,
            "\u{100}\u{101}:2",
        ),
    ];
    for (source, expected) in cases {
        let actual = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, expected, "{source}");
    }
}

#[test]
fn add_join_bytecode_emission_and_bounds() {
    let cases = [
        ("function f(a, b) { return a + ':' + b; }", 1, 0),
        ("function f(a, g) { return a + ':' + g(); }", 1, 1),
        ("function f(a, b) { return 1 + 2 + 'a' + b; }", 1, 0),
        ("function f(a, b) { return a + b + 'c'; }", 0, 0),
        ("function f(a, b) { return a + (b + 'c'); }", 0, 0),
    ];
    for (source, joins, guards) in cases {
        let (chunks, _, _) = super::compile_source(source).expect("compile");
        assert_eq!(count_ext(&chunks, ExtOp::AddJoin), joins, "{source}");
        assert_eq!(count_ext(&chunks, ExtOp::ToAddPrim), guards, "{source}");
    }
}

#[test]
fn add_join_swap_roundtrip_and_verifier() {
    let (chunks, _, _) =
        super::compile_source("function f(a, g) { return a + '-' + g(); }").expect("compile");
    let body = bodies(&chunks)
        .into_iter()
        .find(|body| {
            body.code.iter().any(|&word| {
                decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::AddJoin as u8
            })
        })
        .expect("AddJoin body");
    let bytes = serialize_chunk(body);
    let decoded = deserialize_chunk(&bytes).expect("decode");
    verify_chunk(&decoded).expect("decoded verifies");
    let mut bad = decoded;
    let pc = bad
        .code
        .iter()
        .position(|&word| decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::AddJoin as u8)
        .expect("AddJoin");
    let payload = bad.code[pc + 1];
    let start = payload & 0xFF;
    let count = u16::from((payload >> 8) as u8);
    let max = bad.max_regs;
    assert!(start + u32::from(count) <= u32::from(max));
    let too_many = u32::from(max) - start + 1;
    let too_many = u8::try_from(too_many).expect("count fits u8");
    bad.code[pc + 1] = start | (u32::from(too_many) << 8);
    assert!(verify_chunk(&bad).is_err());
}
