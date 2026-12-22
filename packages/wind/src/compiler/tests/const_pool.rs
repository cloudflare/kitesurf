// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for constant pools over 65535 entries and chunked array keys.

use std::sync::{Mutex, MutexGuard};

use super::compile_source;
use crate::compiler::bytecode::{ChunkArena, ChunkBody, ExtOp, Opcode, decode_a, decode_op};
use crate::compiler::{instruction_words, verify_chunk};
use crate::value::ChunkId;

// Large literals parse and compile dozens of megabytes, so run one at a time.
static HEAVY: Mutex<()> = Mutex::new(());

fn heavy() -> MutexGuard<'static, ()> {
    HEAVY.lock().unwrap_or_else(|error| error.into_inner())
}

fn root_body(chunks: &ChunkArena, id: ChunkId) -> &ChunkBody {
    chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("resident root chunk")
}

fn has_opcode(body: &ChunkBody, target: Opcode) -> bool {
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == target {
            return true;
        }
        pc += instruction_words(word);
    }
    false
}

fn has_ext_op(body: &ChunkBody, target: ExtOp) -> bool {
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext && decode_a(word) == target as u8 {
            return true;
        }
        pc += instruction_words(word);
    }
    false
}

fn has_new_ext_op(body: &ChunkBody) -> bool {
    has_ext_op(body, ExtOp::LoadConstWide) || has_ext_op(body, ExtOp::NewRegExpRegs)
}

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("const pool case: {error}"))
}

fn numbered(start: usize, count: usize) -> String {
    let items: Vec<String> = (0..count)
        .map(|offset| (start + offset).to_string())
        .collect();
    items.join(",")
}

#[test]
fn holes_past_the_smi_index_limit_use_an_incremented_key() {
    let _guard = heavy();
    let source = format!("[{}]", ",".repeat(98_304));
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(body.consts.is_empty(), "holes interned constants");
    assert!(has_opcode(body, Opcode::AddIntImm));
}

#[test]
fn wide_constants_load_numbers_past_the_old_pool_limit() {
    let _guard = heavy();
    let source = format!("var a=[{}]; a.length", numbered(32_768, 65_537));
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(body.consts.len() > 65_535);
    assert!(has_ext_op(body, ExtOp::LoadConstWide));
    assert_eq!(eval(&source), "65537");
}

#[test]
fn wide_constants_use_register_sourced_regexp() {
    let _guard = heavy();
    let source = format!(
        "var a=[{}]; var r=/x/gi; r.source+\":\"+r.flags",
        numbered(32_768, 65_537)
    );
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(has_ext_op(body, ExtOp::NewRegExpRegs));
    assert_eq!(eval(&source), "x:gi");
}

#[test]
fn repeated_string_literals_past_the_pool_limit_compile() {
    let _guard = heavy();
    let items: Vec<&str> = vec!["\"0px\""; 65_537];
    let source = format!("var a=[{}]; a.length", items.join(","));
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert_eq!(eval(&source), "65537");
}

#[test]
fn small_array_uses_the_narrow_path() {
    let source = "var a = [1,2,3,4,5]; a.length";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(!has_ext_op(body, ExtOp::LoadConstWide));
    assert!(!has_opcode(body, Opcode::AddIntImm));
    assert_eq!(eval(source), "5");
}

#[test]
fn array_at_the_smi_index_limit_keeps_per_index_keys() {
    let source = format!("var a = [{}]; a.length", numbered(0, 300));
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(!has_opcode(body, Opcode::AddIntImm));
    assert_eq!(eval(&source), "300");
}

#[test]
fn large_byte_array_keeps_the_constant_pool_small() {
    let _guard = heavy();
    let items: Vec<String> = (0..100_000)
        .map(|index| (index % 256).to_string())
        .collect();
    let source = format!("new Uint8Array([{}]).length", items.join(","));
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(
        body.consts.len() <= 16,
        "const pool grew to {}",
        body.consts.len()
    );
}

#[test]
fn ordinary_regexp_uses_the_narrow_ext_op() {
    let source = "var r = /x/gi; r.source + \":\" + r.flags";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(has_ext_op(body, ExtOp::NewRegExp));
    assert!(!has_ext_op(body, ExtOp::NewRegExpRegs));
    assert_eq!(eval(source), "x:gi");
}

#[test]
fn ordinary_literals_keep_narrow_instructions() {
    let source = "var a = [1,2,3]; var s = \"x\" + \"y\"; var r = /x/gi; \
                  [a.length, s, r.source, r.flags].join(\"|\")";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(has_opcode(body, Opcode::LoadConst));
    assert!(has_ext_op(body, ExtOp::NewRegExp));
    assert!(!has_new_ext_op(body));
    assert!(!has_opcode(body, Opcode::AddIntImm));
    assert_eq!(eval(source), "3|xy|x|gi");
}

#[test]
fn chunked_array_evaluates_in_order_and_keeps_holes() {
    let _guard = heavy();
    let mut parts = Vec::with_capacity(70_000);
    for index in 0..70_000 {
        let part = match index {
            32_767 => "32767".to_owned(),
            32_768 => "32768".to_owned(),
            39_999 => "(log.push(\"before\"),39999)".to_owned(),
            40_000 => "probe()".to_owned(),
            40_001 => "(log.push(\"after\"),40001)".to_owned(),
            50_000 => String::new(),
            _ => index.to_string(),
        };
        parts.push(part);
    }
    let source = format!(
        "var log=[]; function probe(){{log.push(\"call\");return 4242;}} \
         var a=[{}]; \
         [log.join(\",\"),a[32767],a[32768],a[40000],a.length,\
          Object.prototype.hasOwnProperty.call(a,50000),50000 in a,a[50000]].join(\"|\")",
        parts.join(",")
    );
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert_eq!(
        eval(&source),
        "before,call,after|32767|32768|4242|70000|false|false|"
    );
}
