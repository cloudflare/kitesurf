// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for constant pools over 65535 entries and chunked array keys.

use std::sync::{Mutex, MutexGuard};

use super::compile_source;
use crate::atom::AtomTable;
use crate::compiler::bytecode::{
};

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

fn named_body<'a>(chunks: &'a ChunkArena, atoms: &AtomTable, name: &str) -> &'a ChunkBody {
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident())
            && atoms.resolve(body.name) == Some(name)
        {
            return body;
        }
    }
    panic!("chunk named {name} not found");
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
fn wide_tagged_template_keeps_strings_raw_values_and_identity() {
    let _guard = heavy();
    let source = format!(
        "var first; \
         function t(strings, v) {{ \
           var same = first === undefined || first === strings; \
           first = strings; \
           return [strings.length, strings.join(\",\"), strings.raw.join(\",\"), v, same] \
             .join(\"|\"); \
         }} \
         function f() {{ \
           var out = []; \
           for (var i = 0; i < 2; i++) out.push(t`a${{1}}b`); \
           return out.join(\";\"); \
         }} f()",
        numbered(32_768, 70_000)
    );
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    let body = named_body(&chunks, &atoms, "f");
    verify_chunk(body).expect("verify");
    let (_pc, header, payload) = template_at(body);
    let first = (payload & 0xFFFF) | (u32::from(decode_bx(header) >> 8) << 16);
    assert!(first > 65_535, "template first {first} was narrow");
    assert_eq!(eval(&source), "2|a,b|a,b|1|true;2|a,b|a,b|1|true");
}

#[test]
fn small_tagged_template_keeps_narrow_instruction_words() {
    let source = "function f(t){ return t`a${1}b`; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = named_body(&chunks, &atoms, "f");
    verify_chunk(body).expect("verify");
    let (_pc, header, payload) = template_at(body);
    assert_eq!(decode_bx(header) >> 8, 0);
    assert_eq!(payload & 0xFFFF, 0);
    assert_eq!(payload >> 16, 2);
}

#[test]
fn verifier_rejects_template_first_outside_constants() {
    let source = "function f(t){ return t`a${1}b`; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let base = named_body(&chunks, &atoms, "f").clone();
    verify_chunk(&base).expect("baseline verifies");
    let (pc, header, payload) = template_at(&base);

    let mut bad_low = base.clone();
    bad_low.code[pc + 1] = (payload & 0xFFFF_0000) | bad_low.consts.len() as u32;
    assert!(verify_chunk(&bad_low).is_err());

    let mut bad_high = base;
    let arg0 = decode_bx(header);
    let bad_arg0 = (arg0 & 0xFF) | (1 << 8);
    bad_high.code[pc] = encode_abx(Opcode::Ext, ExtOp::GetTemplate as u8, bad_arg0);
    assert!(verify_chunk(&bad_high).is_err());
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
#[test]
fn const_array_packs_strings_and_isolates_mutations() {
    let source = "function days() { return [\"Sun\", \"Mon\", \"Tue\", \"Wed\", \
                  \"a string longer than the short-string form holds\", \"日本語\"]; } \
                  function mixed() { return [\"x\", 1, null, \"y\", \"日本語\"]; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = named_body(&chunks, &atoms, "days");
    verify_chunk(body).expect("verify");
    assert_eq!(body.const_arrays().len(), 1);
    assert!(matches!(body.const_arrays()[0], ConstArray::Values(ref v) if v.len() == 6));
    assert!(has_ext_op(body, ExtOp::NewConstArray));
    let string_consts = body
        .consts
        .iter()
        .copied()
        .filter(|v| v.is_string())
        .count();
    assert_eq!(string_consts, 6);
    assert_eq!(named_body(&chunks, &atoms, "mixed").const_arrays().len(), 1);
    let (chunks, atoms, _) =
        compile_source("function dyn(v) { return [v, \"a\", \"b\", \"c\"]; }").expect("compile");
    let body = named_body(&chunks, &atoms, "dyn");
    assert!(body.const_arrays().is_empty());
    assert!(!has_ext_op(body, ExtOp::NewConstArray));

    let mutations = "function days() { return [\"Sun\", \"Mon\", \"Tue\", \"Wed\"]; } \
        var a = days(); a[0] = \"X\"; a.push(\"Y\"); a.sort(); a.reverse(); \
        a.length = 2; a.splice(1, 1, \"Z\"); \
        [a.length, a.join(\",\"), days().join(\",\")].join(\";\")";
    assert_eq!(eval(mutations), "2;Y,Z;Sun,Mon,Tue,Wed");
    let mixed = "function mixed(){ return [\"x\", 1, null, \"y\"]; } \
        var m = mixed(); m[1] = 9; m.push(\"z\"); \
        [m.join(\",\"), mixed().join(\",\"), mixed().length].join(\";\")";
    assert_eq!(eval(mixed), "x,9,,y,z;x,1,,y;4");

    // The elements are shared from the third evaluation on, so write to every one of several.
    let shared = "function days() { return [\"Sun\", \"Mon\", \"Tue\", \"Wed\"]; } \
        var bad = 0, kept = []; \
        for (var i = 0; i < 12; i++) { \
          var a = days(); \
          if (a.join() !== \"Sun,Mon,Tue,Wed\") bad++; \
          if (i % 4 === 0) a[1] = i; else if (i % 4 === 1) a.push(i); \
          else if (i % 4 === 2) a.reverse(); else a.length = 1; \
          kept.push(a); \
        } \
        [bad, kept[8].join(), kept[9].join(), kept[10].join(), kept[11].join()].join(\";\")";
    assert_eq!(
        eval(shared),
        "0;Sun,8,Tue,Wed;Sun,Mon,Tue,Wed,9;Wed,Tue,Mon,Sun;Sun"
    );
}

#[test]
fn const_array_strings_survive_young_and_full_collections() {
    let mut engine = Engine::new().expect("engine");
    let expected = "Sun|Mon|Tue|Wed|a string longer than the short-string form holds|日本語";
    let source = "function days() { return [\"Sun\", \"Mon\", \"Tue\", \"Wed\", \
                  \"a string longer than the short-string form holds\", \"日本語\"]; }";
    engine
        .eval_script(&format!("{source} var kept = days(); 0"))
        .expect("setup");
    for _ in 0..2 {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut crate::DefaultHost);
        vm.collect_garbage(&mut crate::DefaultHost);
    }
    assert_eq!(
        engine.eval_script("kept.join(\"|\")").expect("kept"),
        expected
    );
    engine.eval_script("kept = null; 0").expect("drop");
    for _ in 0..2 {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut crate::DefaultHost);
        vm.collect_garbage(&mut crate::DefaultHost);
    }
    assert_eq!(
        engine.eval_script("days().join(\"|\")").expect("fresh"),
        expected
    );
}

