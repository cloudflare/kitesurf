// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for constant pools over 65535 entries and chunked array keys.

use std::sync::{Mutex, MutexGuard};
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::compile_source;
use crate::atom::AtomTable;
use crate::Engine;
use crate::compiler::bytecode::{
    ChunkArena, ChunkBody, ConstArray, ExtOp, Opcode, decode_a, decode_bx, decode_op, encode_abx,
};
use crate::compiler::{deserialize_chunk, instruction_words, serialize_chunk, verify_chunk};
use crate::value::{ChunkId, Value};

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
    let source = format!(
        "var x=1.5; var a=[x,{}]; a.length",
        numbered(32_768, 65_536)
    );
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
        "var x=0; var a=[x,{}]; var r=/x/gi; r.source+\":\"+r.flags",
        numbered(32_768, 65_536)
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
           var x = 0; var a = [x, {}]; \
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

#[cfg(not(feature = "gc_zeal"))]
fn numbered_names(count: usize, value: &str) -> String {
    let items: Vec<String> = (0..count)
        .map(|index| format!("k{index}:{}", value.replace('#', &index.to_string())))
        .collect();
    items.join(",")
}

#[test]
#[cfg(not(feature = "gc_zeal"))]
fn names_past_the_table_limit_are_taken_from_constants() {
    let _guard = heavy();
    let source = format!(
        "var o={{{},get late(){{return this.k69999+1}},set late(v){{this.k0=v}},\
         twice(){{return 2*this.k65536}},'5':'five',k3:'again',fresh:()=>1,\
         __proto__:{{inherited:'yes'}}}}; var after=o.k65535; o.late=-1; \
         [o.k0,o.k49151,o.k49152,after,o.k69999,o.late,o.twice(),o[5],o.k3,o.fresh.name,\
         o.twice.name,o.inherited,Object.keys(o).length,Object.keys(o)[69999],\
         Object.getOwnPropertyDescriptor(o,'late').get.name].join('|')",
        numbered_names(70_000, "#")
    );
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(body.atoms().len() < 65_535);
    assert!(has_ext_op(body, ExtOp::DefineComputedProp));
    assert_eq!(
        eval(&source),
        "-1|49151|49152|65535|69999|70000|131072|five|again|fresh|twice|yes|70004|k69998|get late"
    );
}

#[test]
#[cfg(not(feature = "gc_zeal"))]
fn records_after_a_full_name_table_share_the_constants_of_their_fields() {
    let _guard = heavy();
    let names = numbered_names(50_000, "0");
    let compile = |records: usize| {
        let list = vec!["{late_a:0,late_b:0}"; records].join(",");
        let source = format!("var o={{{names}}}; var list=[{list}]; list.length");
        let (chunks, _, id) = compile_source(&source).expect("compile");
        root_body(&chunks, id).consts.len()
    };
    assert_eq!(compile(100), compile(1));
}

#[test]
fn a_literal_with_hundreds_of_names_keeps_them_in_the_table() {
    let items: Vec<String> = (0..600).map(|index| format!("k{index}:{index}")).collect();
    let source = format!(
        "var o = {{{},get late(){{return 7}}}}; [o.k0, o.k599, o.late].join()",
        items.join(",")
    );
    let (chunks, _, id) = compile_source(&source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(has_ext_op(body, ExtOp::DefineDataProp));
    assert!(has_ext_op(body, ExtOp::DefineGetter));
    assert!(!has_ext_op(body, ExtOp::DefineComputedProp));
    assert_eq!(eval(&source), "0,599,7");
}

#[test]
fn const_array_packs_i32_f64_and_primitive_values() {
    let source = "var a = [0, -1, 2e4, 0xff, (42), +7, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,]; \
                  [a.length, a[1], a[2], a[3], a[4], a[5]].join(\",\")";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert_eq!(body.const_arrays().len(), 1);
    assert!(matches!(body.const_arrays()[0], ConstArray::I32(ref v) if v.len() == 16));
    assert!(has_ext_op(body, ExtOp::NewConstArray));
    assert_eq!(eval(source), "16,-1,20000,255,42,7");

    let source = "var b = [1, 2.5, -0, 1e309, 3000000000, -(1.25), 6, 7, 8, 9, 10, 11, \
                  12, 13, 14, 15]; \
                  [b.length, Object.is(b[0], 1), b[1], Object.is(b[2], -0), \
                  b[3] === Infinity, b[4], b[5]].join(\",\")";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert_eq!(body.const_arrays().len(), 1);
    assert!(matches!(body.const_arrays()[0], ConstArray::F64(ref v)
            if v.len() == 16 && v[2].is_sign_negative()));
    assert_eq!(eval(source), "16,true,2.5,true,true,3000000000,-1.25");

    let source = "var c = [1, null, true, false, void 0, -0, 1.5, 7, 8, 9, 10, 11, \
                  12, 13, 14, 15]; \
                  [c.length, c[1] === null, c[2], c[3], c[4] === undefined, 4 in c, \
                  Object.is(c[5], -0), c[6]].join(\",\")";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert_eq!(body.const_arrays().len(), 1);
    assert!(matches!(body.const_arrays()[0], ConstArray::Values(ref v) if v.len() == 16));
    assert_eq!(eval(source), "16,true,true,false,true,true,true,1.5");

    let source = "var s = [0,1,2]; s.length";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(body.const_arrays().is_empty());
    assert!(!has_ext_op(body, ExtOp::NewConstArray));
    assert_eq!(eval(source), "3");
}

#[test]
fn const_array_packs_four_elements_and_skips_three() {
    let source = "var a = [1, 2, 3, 4]; [a.length, a[0], a[3]].join(\",\")";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert_eq!(body.const_arrays().len(), 1);
    assert!(matches!(body.const_arrays()[0], ConstArray::I32(ref v)
            if v.as_ref() == [1, 2, 3, 4]));
    assert!(has_ext_op(body, ExtOp::NewConstArray));
    assert_eq!(eval(source), "4,1,4");

    let source = "var b = [1, 2.5, -0, 4]; \
                  [b.length, b[1], Object.is(b[2], -0)].join(\",\")";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert_eq!(body.const_arrays().len(), 1);
    assert!(matches!(body.const_arrays()[0], ConstArray::F64(ref v)
            if v.len() == 4 && v[2].is_sign_negative()));
    assert_eq!(eval(source), "4,2.5,true");

    let source = "var c = [1, null, true, void 0]; \
                  [c.length, c[1] === null, c[2], c[3] === undefined, 3 in c].join(\",\")";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert_eq!(body.const_arrays().len(), 1);
    assert!(matches!(body.const_arrays()[0], ConstArray::Values(ref v) if v.len() == 4));
    assert_eq!(eval(source), "4,true,true,true,true");

    let source = "var s = [1, 2, 3]; s.length";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(body.const_arrays().is_empty());
    assert!(!has_ext_op(body, ExtOp::NewConstArray));
    assert_eq!(eval(source), "3");
}

#[test]
fn const_array_falls_back_on_holes_identifiers_and_isolates_mutations() {
    let source = "var h = [1,,3,4,5,6,7,8,9,10,11,12,13,14,15,16]; \
                  [h.length, 1 in h, h[0], h[2]].join(\",\")";
    let (chunks, _, id) = compile_source(source).expect("compile");
    let body = root_body(&chunks, id);
    verify_chunk(body).expect("verify");
    assert!(body.const_arrays().is_empty());
    assert_eq!(eval(source), "16,false,1,3");

    let source = "function f() { var undefined = 99; var NaN = 77; \
                  return [undefined, NaN, 1,2,3,4,5,6,7,8,9,10,11,12,13,14] \
                    .slice(0,2).join(\",\"); } f()";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    assert!(named_body(&chunks, &atoms, "f").const_arrays().is_empty());
    assert_eq!(eval(source), "99,77");

    let source = "function mkI(){ return [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]; } \
                  function mkF(){ return [2.5,1,-0,3,4,5,6,7,8,9,10,11,12,13,14,15]; } \
                  function mkV(){ return [null,true,false,void 0,-0,1.5,7,8,9,10,11,12,13,14,15,16]; } \
                  var a=mkI(); a[0]=999; a.push(1); \
                  var b=mkF(); b[1]=999; b.push(1); \
                  var c=mkV(); c[0]=999; c.push(1); \
                  [mkI().length, mkI()[0], mkF().length, mkF()[1], Object.is(mkF()[2], -0), \
                   mkV().length, mkV()[1] === true].join(\",\")";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["mkI", "mkF", "mkV"] {
        assert_eq!(named_body(&chunks, &atoms, name).const_arrays().len(), 1);
    }
    assert_eq!(eval(source), "16,0,16,1,true,16,true");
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

#[test]
fn const_array_swap_roundtrip_and_verifier_rejections() {
    let source = "function f() { return [[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15], \
                  [1,2.5,-0,3,4,5,6,7,8,9,10,11,12,13,14,15], \
                  [1,null,true,false,void 0,-0,6,7,8,9,10,11,12,13,14,15]]; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = named_body(&chunks, &atoms, "f");
    verify_chunk(body).expect("verify");
    assert_eq!(body.const_arrays().len(), 3);
    let decoded = deserialize_chunk(&serialize_chunk(body)).expect("decode");
    verify_chunk(&decoded).expect("verify decoded");
    assert!(
        decoded
            .const_arrays()
            .iter()
            .zip(body.const_arrays())
            .all(|(a, b)| a.same(b))
    );

    let valid = ChunkBody {
        max_regs: 1,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::NewConstArray as u8, 0),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        cold: ChunkBody::pack_cold(
            Vec::new(),
            Box::default(),
            Vec::new(),
            vec![ConstArray::I32(vec![1i32; 16].into_boxed_slice())].into_boxed_slice(),
            Box::default(),
            0,
        ),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&valid).is_ok());

    let mut empty = valid.clone();
    empty.set_const_arrays(Box::default());
    assert!(verify_chunk(&empty).is_err());

    let mut bad_reg = valid.clone();
    bad_reg.code[0] = encode_abx(Opcode::Ext, ExtOp::NewConstArray as u8, 1);
    assert!(verify_chunk(&bad_reg).is_err());

    for value in [
        Value::EMPTY,
        Value::from_string(crate::value::StringId::EMPTY),
        Value::from_bits(0x7ff8_0000_0000_0001),
    ] {
        let mut bad = valid.clone();
        bad.set_const_arrays(Box::from([ConstArray::Values(
            vec![value].into_boxed_slice(),
        )]));
        assert!(verify_chunk(&bad).is_err());
    }

    let mut oversized = valid;
    oversized.set_const_arrays(Box::from([ConstArray::I32(
        vec![0i32; crate::builtins::MAX_DENSE_ARRAY_LEN as usize + 1].into_boxed_slice(),
    )]));
    assert!(verify_chunk(&oversized).is_err());
}

#[test]
fn const_array_charges_fuel_and_stops_tight_loops() {
    let items = numbered(0, 1_000);
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1_000);
    let source = format!("var a = [{items}]; a.length");
    assert_eq!(engine.eval_script(&source).expect("single run"), "1000");
    assert_eq!(engine.realm().vm.fuel, 969);

    engine.realm_mut().vm.reset_fuel(100);
    let error = engine
        .eval_script(&format!("var a; while (true) {{ a = [{items}]; }}"))
        .expect_err("tight loop");
    assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);
}

#[test]
fn mul_mod_emits_only_for_private_unchanged_local_modulus_and_verifies() {
    let source = "function f(a, b, m) { return (a * b) % m; } \
                  function g(a, m) { return (a ** 2n) % m; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["f", "g"] {
        let body = named_body(&chunks, &atoms, name);
        verify_chunk(body).expect("verify");
        assert!(has_ext_op(body, ExtOp::MulMod), "{name}");
    }
    let source = "function h(a) { let m = 7n; const c = () => m; \
                  return (a * 3n) % m; } \
                  function k(a) { let m = 7n; return ((m = 5n) * a) % m; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["h", "k"] {
        let body = named_body(&chunks, &atoms, name);
        verify_chunk(body).expect("verify");
        assert!(!has_ext_op(body, ExtOp::MulMod), "{name}");
    }
    let valid = ChunkBody {
        max_regs: 1,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::MulMod as u8, 0),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&valid).is_ok());
    let mut bad_flags = valid.clone();
    bad_flags.code[1] = 2u32 << 24;
    assert!(verify_chunk(&bad_flags).is_err());
    for payload in [1u32, 1 << 8, 1 << 16] {
        let mut bad_reg = valid.clone();
        bad_reg.code[1] = payload;
        assert!(verify_chunk(&bad_reg).is_err());
    }
    let mut bad_dst = valid;
    bad_dst.code[0] = encode_abx(Opcode::Ext, ExtOp::MulMod as u8, 1);
    assert!(verify_chunk(&bad_dst).is_err());
}

#[test]
fn tail_append_emits_for_private_string_loops_and_verifies() {
    let source = "function f() { let s = ''; for (let i = 0; i < 5; i++) s += 'a'; return s; } \
                  function g() { let s = ''; let i = 0; while (i < 5) { s += 'a'; i++; } return s; } \
                  function h() { let s = ''; let i = 0; do { s += 'a'; i++; } while (i < 5); return s; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["f", "g", "h"] {
        let body = named_body(&chunks, &atoms, name);
        verify_chunk(body).expect("verify");
        assert!(has_ext_op(body, ExtOp::AppendLocal), "{name}");
        assert!(has_ext_op(body, ExtOp::SealTail), "{name}");
    }
    let source = "function num(a) { var s = 0; for (let i = 0; i < 4; i++) s += a[i]; return s; } \
                  function read() { let s = ''; for (let i = 0; i < 5; i++) { s += 'a'; if (s.length > 5) break; } return s; } \
                  function cap() { let s = ''; for (let i = 0; i < 5; i++) s += 'a'; return () => s; } \
                  function ret() { let s = ''; for (let i = 0; i < 5; i++) { s += 'a'; if (i === 2) return s; } return s; } \
                  function args(s) { for (let i = 0; i < 5; i++) s += 'a'; return s.length + ':' + arguments[0].length; } \
                  function self_add() { let s = 'x'; for (let i = 0; i < 5; i++) s += s; return s; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["num", "read", "cap", "ret", "args", "self_add"] {
        let body = named_body(&chunks, &atoms, name);
        verify_chunk(body).expect("verify");
        assert!(!has_ext_op(body, ExtOp::AppendLocal), "{name}");
    }
    let valid = ChunkBody {
        max_regs: 1,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::AppendLocal as u8, 0),
            0,
            encode_abx(Opcode::Ext, ExtOp::SealTail as u8, 0),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&valid).is_ok());
    let mut bad_arg0 = valid.clone();
    bad_arg0.code[0] = encode_abx(Opcode::Ext, ExtOp::AppendLocal as u8, 1);
    assert!(verify_chunk(&bad_arg0).is_err());
    let mut bad_wide_arg0 = valid.clone();
    bad_wide_arg0.code[0] = encode_abx(Opcode::Ext, ExtOp::AppendLocal as u8, 256);
    assert!(verify_chunk(&bad_wide_arg0).is_err());
    let mut bad_payload = valid.clone();
    bad_payload.code[1] = 1;
    assert!(verify_chunk(&bad_payload).is_err());
    let mut bad_wide_payload = valid;
    bad_wide_payload.code[1] = 256;
    assert!(verify_chunk(&bad_wide_payload).is_err());
}

#[test]
fn verify_chunk_tail_safety_and_ends_safely_parity() {
    let ret = ChunkBody {
        max_regs: 1,
        code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&ret).is_ok());
    let throw = ChunkBody {
        max_regs: 1,
        code: Box::from([encode_abx(Opcode::Ext, ExtOp::Throw as u8, 0), 0]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&throw).is_ok());
    let empty = ChunkBody {
        max_regs: 1,
        code: Box::from([]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&empty).is_err());
    let load = ChunkBody {
        max_regs: 1,
        code: Box::from([encode_abx(Opcode::LoadSmi, 0, 1)]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&load).is_err());
    let truncated = ChunkBody {
        max_regs: 1,
        code: Box::from([encode_abx(Opcode::Ext, ExtOp::Throw as u8, 0)]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&truncated).is_err());
    let seal = ChunkBody {
        max_regs: 1,
        code: Box::from([encode_abx(Opcode::Ext, ExtOp::SealTail as u8, 0), 0]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&seal).is_err());
    let out = crate::eval_fresh(
        "let log = [];
function f() {
  using r = { [Symbol.dispose]() { log.push('d'); } };
  log.push('b');
  return 7;
}
function g() { throw 'boom'; }
let r = f();
let err = '';
try { g(); } catch (e) { err = e; }
r + ':' + log.join(',') + ':' + err",
    )
    .expect("eval");
    assert_eq!(out, "7:b,d:boom");
}
