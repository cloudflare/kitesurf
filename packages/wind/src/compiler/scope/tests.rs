// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::fmt::Write as _;
use core::num::NonZeroU32;

use crate::DefaultHost;
use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::{ChunkArena, ExtOp, Opcode, decode_a, decode_op};
use crate::compiler::{compile_script, instruction_words, verify_chunk};
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::parser::parse_script;
use crate::realm::Realm;
use crate::value::{ChunkId, Value};

use super::small_collections::{self, capture_binding_probes, reset_capture_binding_probes};
use super::{Binding, BindingKind, ScopeFrame};

fn eval_ast(source: &str) -> Result<Value, JsError> {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let program = parse_script(source, &mut vm.atoms, false)?;
    let id = compile_script(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks, false)?;
    for index in 1..=vm.chunks.len() {
        let raw = NonZeroU32::new(index as u32).expect("nonzero chunk id");
        let body = vm
            .chunks
            .get(ChunkId::new(raw))
            .and_then(|chunk| chunk.as_resident())
            .expect("resident chunk");
        verify_chunk(body).expect("emitted chunk verifies");
    }
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let mut host = DefaultHost;
    vm.execute_chunk(id, this, &[], &mut host)
}

fn is_undefined(source: &str) -> bool {
    matches!(eval_ast(source), Ok(value) if value.is_undefined())
}

fn is_true(source: &str) -> bool {
    matches!(eval_ast(source), Ok(value) if value.as_bool() == Some(true))
}

fn throws_reference_error(source: &str) -> bool {
    matches!(eval_ast(source), Err(error) if error.kind == ErrorKind::ReferenceError)
}

fn with_wide_locals(body: &str) -> String {
    let locals: String = (0..300)
        .map(|index| format!("let v{index} = {index};"))
        .collect();
    format!("(() => {{ {locals} {body} }})()")
}

fn compile_ast(source: &str) -> Result<(ChunkArena, AtomTable, ChunkId), JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_script(source, &mut atoms, false)?;
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let id = compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)?;
    Ok((chunks, atoms, id))
}

fn decl_list(prefix: &str, n: usize) -> String {
    (0..n)
        .map(|index| format!("{prefix}{index}={index}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn ref_list(prefix: &str, n: usize) -> String {
    (0..n)
        .map(|index| format!("{prefix}{index}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn upvvar_source(n: usize) -> String {
    format!(
        "function outer(){{var {};return function inner(){{return [{}];}};}} outer();",
        decl_list("v", n),
        ref_list("v", n)
    )
}

fn upvvar_chain_source(n: usize) -> String {
    format!(
        "function outer(){{var {};return function mid(){{return function inner(){{return [{}];}};}};}} outer();",
        decl_list("v", n),
        ref_list("v", n)
    )
}

fn upvvar_repeat_source(n: usize, repeats: usize) -> String {
    let tail = (0..repeats)
        .map(|_| format!("v{}", n - 1))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "function outer(){{var {};return function inner(){{return [{},{}];}};}} outer();",
        decl_list("v", n),
        ref_list("v", n),
        tail
    )
}

fn dump_chunks(chunks: &ChunkArena, atoms: &AtomTable, root: ChunkId) -> String {
    let mut out = String::new();
    dump_chunk(chunks, atoms, root, &mut out);
    out
}

fn dump_chunk(chunks: &ChunkArena, atoms: &AtomTable, id: ChunkId, out: &mut String) {
    let body = chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("resident chunk");
    let name = atoms.resolve(body.name).unwrap_or_default();
    writeln!(
        out,
        "chunk {name:?} flags={:#x} params={} length={} max_regs={} expected={} ctor={} spans={}",
        body.flags.0,
        body.param_count,
        body.length,
        body.max_regs,
        body.expected_slots,
        body.ctor_samples,
        body.spans.len()
    )
    .expect("format chunk");
    write!(out, " code").expect("format chunk");
    for word in &body.code {
        write!(out, " {word:08x}").expect("format chunk");
    }
    writeln!(out).expect("format chunk");
    write!(out, " consts").expect("format chunk");
    for value in &body.consts {
        write!(out, " {:016x}", value.to_bits()).expect("format chunk");
    }
    writeln!(out).expect("format chunk");
    write!(out, " atoms").expect("format chunk");
    for atom in &body.atoms {
        let text = atoms.resolve(*atom).unwrap_or_default();
        write!(out, " {text:?}").expect("format chunk");
    }
    writeln!(out).expect("format chunk");
    write!(out, " ics").expect("format chunk");
    for cache in &body.ics {
        let text = atoms.resolve(cache.atom).unwrap_or_default();
        write!(
            out,
            " {text:?}:{}:{}:{}",
            cache.shape.0, cache.slot_or_pic, cache.aux
        )
        .expect("format chunk");
    }
    writeln!(out).expect("format chunk");
    write!(out, " upvalues").expect("format chunk");
    for upvalue in &body.upvalues {
        let local = u8::from(upvalue.is_local);
        write!(out, " {local}:{}", upvalue.index).expect("format chunk");
    }
    writeln!(out).expect("format chunk");
    write!(out, " handlers").expect("format chunk");
    for handler in &body.handlers {
        write!(
            out,
            " {}-{}@{}:{}:{}",
            handler.try_start,
            handler.try_end,
            handler.handler_pc,
            handler.catch_reg,
            u8::from(handler.is_finally)
        )
        .expect("format chunk");
    }
    writeln!(out, " pics={}", body.pics.len()).expect("format chunk");
    for child in &body.child_chunks {
        dump_chunk(chunks, atoms, *child, out);
    }
}

const NESTED_CLOSURE_SOURCE: &str = "function outer(){var a=1,b=2; \
    return function mid(){return function inner(){return () => a+b;};};} outer();";

const NESTED_CLOSURE_GOLDEN: &str = r#"chunk "script" flags=0x0 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=10
 code 00001027 00000000 00011227 00000000 00010f27 00000000 0000011f 00000203 00000122 00000125
 consts
 atoms "outer"
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "outer" flags=0x0 params=0 length=0 max_regs=5 expected=0 ctor=0 spans=6
 code 00010102 00020202 00041227 00000000 00040300 00000325
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "mid" flags=0x0 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=4
 code 00021227 00000000 00020100 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues 1:1 1:2
 handlers pics=0
chunk "inner" flags=0x0 params=0 length=0 max_regs=2 expected=0 ctor=0 spans=3
 code 00011227 00000000 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues 0:0 0:1
 handlers pics=0
chunk "" flags=0x2 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=4
 code 00000120 00010220 02010104 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues 0:0 0:1
 handlers pics=0
"#;

#[test]
fn nested_closure_chunks_match_golden() {
    let (chunks, atoms, id) = compile_ast(NESTED_CLOSURE_SOURCE).expect("compile");
    let dump = dump_chunks(&chunks, &atoms, id);
    assert_eq!(dump, NESTED_CLOSURE_GOLDEN);
}

fn wide_local_source() -> String {
    let decls: String = (0..220)
        .map(|index| format!("let v{index}={index};"))
        .collect();
    format!("(function(){{ {decls} return [v0,v219]; }})();")
}

const WIDE_LOCAL_GOLDEN: &str = r#"chunk "script" flags=0x0 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=5
 code 00011227 00000000 00000203 00000122 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "" flags=0x0 params=0 length=0 max_regs=261 expected=0 ctor=0 spans=236
 code 00000102 00010202 00020302 00030402 00040502 00050602 00060702 00070802 00080902 00090a02 000a0b02 000b0c02 000c0d02 000d0e02 000e0f02 000f1002 00101102 00111202 00121302 00131402 00141502 00151602 00161702 00171802 00181902 00191a02 001a1b02 001b1c02 001c1d02 001d1e02 001e1f02 001f2002 00202102 00212202 00222302 00232402 00242502 00252602 00262702 00272802 00282902 00292a02 002a2b02 002b2c02 002c2d02 002d2e02 002e2f02 002f3002 00303102 00313202 00323302 00333402 00343502 00353602 00363702 00373802 00383902 00393a02 003a3b02 003b3c02 003c3d02 003d3e02 003e3f02 003f4002 00404102 00414202 00424302 00434402 00444502 00454602 00464702 00474802 00484902 00494a02 004a4b02 004b4c02 004c4d02 004d4e02 004e4f02 004f5002 00505102 00515202 00525302 00535402 00545502 00555602 00565702 00575802 00585902 00595a02 005a5b02 005b5c02 005c5d02 005d5e02 005e5f02 005f6002 00606102 00616202 00626302 00636402 00646502 00656602 00666702 00676802 00686902 00696a02 006a6b02 006b6c02 006c6d02 006d6e02 006e6f02 006f7002 00707102 00717202 00727302 00737402 00747502 00757602 00767702 00777802 00787902 00797a02 007a7b02 007b7c02 007c7d02 007d7e02 007e7f02 007f8002 00808102 00818202 00828302 00838402 00848502 00858602 00868702 00878802 00888902 00898a02 008a8b02 008b8c02 008c8d02 008d8e02 008e8f02 008f9002 00909102 00919202 00929302 00939402 00949502 00959602 00969702 00979802 00989902 00999a02 009a9b02 009b9c02 009c9d02 009d9e02 009e9f02 009fa002 00a0a102 00a1a202 00a2a302 00a3a402 00a4a502 00a5a602 00a6a702 00a7a802 00a8a902 00a9aa02 00aaab02 00abac02 00acad02 00adae02 00aeaf02 00afb002 00b0b102 00b1b202 00b2b302 00b3b402 00b4b502 00b5b602 00b6b702 00b7b802 00b8b902 00b9ba02 00babb02 00bbbc02 00bcbd02 00bdbe02 00bebf02 00bfc002 00c0c102 00c1c202 00c2c302 00c3c402 00c4c502 00c5c602 00c6c702 00c7c802 00c8c902 00c9ca02 00cacb02 00cbcc02 00cccd02 00cdce02 00cecf02 00cfd002 00d0d102 00d1d202 00d2d302 00d3d402 00d4d502 00d5d602 00d6d702 00d7d802 00d83f27 00000100 00d8d802 00d83f27 00000101 00d9d802 00d83f27 00000102 00dad802 00d83f27 00000103 00dbd802 00d83f27 00000104 0001d900 00da3e27 00000104 00d81327 000002d9 0000d825
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
"#;

#[test]
fn wide_local_chunks_match_golden() {
    let source = wide_local_source();
    let (chunks, atoms, id) = compile_ast(&source).expect("compile");
    let dump = dump_chunks(&chunks, &atoms, id);
    assert_eq!(dump, WIDE_LOCAL_GOLDEN);
}

#[test]
fn capturing_many_vars_is_linear() {
    const N: usize = 512;
    let bound = 4 * N as u64;
    let source = upvvar_source(N);
    small_collections::reset_upvalue_cache_probes();
    compile_ast(&source).expect("compile");
    let probes = small_collections::upvalue_cache_probes();
    assert!(
        probes <= bound,
        "upvalue cache probes {probes} for {N} captures"
    );

    let chain = upvvar_chain_source(N);
    small_collections::reset_upvalue_cache_probes();
    compile_ast(&chain).expect("compile chain");
    let chain_probes = small_collections::upvalue_cache_probes();
    let chain_bound = 8 * N as u64;
    assert!(
        chain_probes <= chain_bound,
        "chain upvalue cache probes {chain_probes} for {N} captures"
    );

    let repeats = 64;
    let repeated = upvvar_repeat_source(N, repeats);
    small_collections::reset_upvalue_cache_probes();
    compile_ast(&repeated).expect("compile repeated");
    let repeated_probes = small_collections::upvalue_cache_probes();
    assert!(
        repeated_probes <= probes + 4 * repeats as u64,
        "repeated references raised probes from {probes} to {repeated_probes}"
    );
}

fn chunk_body(chunks: &ChunkArena, id: ChunkId) -> &crate::compiler::bytecode::ChunkBody {
    chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("resident chunk")
}

fn code_has_close_upvals(code: &[u32]) -> bool {
    let mut at = 0;
    while at < code.len() {
        let word = code[at];
        if decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::CloseUpvals as u8 {
            return true;
        }
        at += instruction_words(word);
    }
    false
}

fn has_close_upvals(chunks: &ChunkArena, id: ChunkId) -> bool {
    let body = chunk_body(chunks, id);
    code_has_close_upvals(&body.code)
        || body
            .child_chunks
            .iter()
            .any(|&child| has_close_upvals(chunks, child))
}

fn test_binding(atom: u32, id: u32) -> Binding {
    Binding {
        atom: Atom(atom),
        reg: 0,
        wide_slot: None,
        id,
        owner: 0,
        kind: BindingKind::Var,
        global: false,
        init_pos: 0,
        needs_tdz: false,
        captured: false,
    }
}

#[test]
fn marking_n_captures_is_linear() {
    const N: usize = 512;
    let source = upvvar_source(N);
    reset_capture_binding_probes();
    compile_ast(&source).expect("compile");
    let probes = capture_binding_probes();
    let bound = 4 * N as u64 + 64;
    assert!(
        probes <= bound,
        "capture binding probes {probes} for {N} captures"
    );

    let shadowing = "function outer(){ var a=1,b=2,c=3; \
        var first = function(){ return a + c; }; \
        var second = function(){ let a = 5; \
        return function(){ return a + b; }; }; \
        return first() + ',' + second()(); } outer() === '4,7'";
    reset_capture_binding_probes();
    compile_ast(shadowing).expect("compile shadowing");
    let shadow_probes = capture_binding_probes();
    assert!(
        shadow_probes <= 64,
        "shadowing capture probes {shadow_probes}"
    );
    assert!(is_true(shadowing));
}

#[test]
fn scope_frame_id_index_marks_only_matching_bindings() {
    let mut frame = ScopeFrame::new(0, 0);
    for index in 0..20u32 {
        frame.push_binding(test_binding(index + 1, 100 + index));
    }
    assert!(frame.mark_captured(103));
    assert!(frame.mark_captured(117));
    assert!(!frame.mark_captured(999));
    for (index, binding) in frame.bindings.iter().enumerate() {
        let expected = index == 3 || index == 17;
        assert_eq!(binding.captured, expected, "binding {index}");
    }

    let mut small = ScopeFrame::new(0, 0);
    small.push_binding(test_binding(1, 7));
    small.push_binding(test_binding(2, 7));
    assert!(small.mark_captured(7));
    assert!(small.bindings[0].captured);
    assert!(!small.bindings[1].captured);
}

const CAPTURE_FIXTURES: &[(&str, &str)] = &[
    (
        "nested",
        "function outer(){ let a=1; { let b=2; return () => a + b; } } outer();",
    ),
    (
        "catch",
        "function f(){ try { throw 3; } catch (e) { return () => e; } } f()();",
    ),
    (
        "block",
        "function g(){ let out=[]; for (let i=0;i<3;i++){ out.push(() => i); } return out; } g();",
    ),
];

fn wide_capture_source() -> String {
    let decls: String = (0..220)
        .map(|index| format!("let v{index}={index};"))
        .collect();
    format!("(function(){{ {decls} const get = () => v219; return get(); }})();")
}

const CAPTURE_SCOPES_GOLDEN: &str = r#"fixture nested
chunk "script" flags=0x0 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=10
 code 00001027 00000000 00011227 00000000 00010f27 00000000 0000011f 00000203 00000122 00000125
 consts
 atoms "outer"
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "outer" flags=0x0 params=0 length=0 max_regs=4 expected=0 ctor=0 spans=5
 code 00010102 00020202 00031227 00000000 00000325
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "" flags=0x2 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=4
 code 00000120 00010220 02010104 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues 1:1 1:2
 handlers pics=0
fixture catch
chunk "script" flags=0x0 params=0 length=0 max_regs=5 expected=0 ctor=0 spans=13
 code 00001027 00000000 00011227 00000000 00010f27 00000000 0000031f 00000403 00000322 00030100 00000203 00000122 00000125
 consts
 atoms "f"
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "f" flags=0x0 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=11
 code 00030202 00021627 00000000 00000515 00021227 00000000 00000225 00021827 00000100 00000203 00000225
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers 0-3@4:1:0 pics=0
chunk "" flags=0x2 params=0 length=0 max_regs=2 expected=0 ctor=0 spans=2
 code 00000120 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues 1:1
 handlers pics=0
fixture block
chunk "script" flags=0x0 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=10
 code 00001027 00000000 00011227 00000000 00010f27 00000000 0000011f 00000203 00000122 00000125
 consts
 atoms "g"
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "g" flags=0x0 params=0 length=0 max_regs=6 expected=0 ctor=0 spans=16
 code 00011327 00000002 00000202 00030230 00000008 00010400 00051227 00000000 06010323 00021827 00000100 01020235 00fffff6 00021827 00000100 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0 "push":0:0:0
 upvalues
 handlers pics=0
chunk "" flags=0x2 params=0 length=0 max_regs=2 expected=0 ctor=0 spans=2
 code 00000120 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues 1:2
 handlers pics=0
fixture wide
chunk "script" flags=0x0 params=0 length=0 max_regs=3 expected=0 ctor=0 spans=5
 code 00011227 00000000 00000203 00000122 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "" flags=0x0 params=0 length=0 max_regs=262 expected=0 ctor=0 spans=242
 code 00000102 00010202 00020302 00030402 00040502 00050602 00060702 00070802 00080902 00090a02 000a0b02 000b0c02 000c0d02 000d0e02 000e0f02 000f1002 00101102 00111202 00121302 00131402 00141502 00151602 00161702 00171802 00181902 00191a02 001a1b02 001b1c02 001c1d02 001d1e02 001e1f02 001f2002 00202102 00212202 00222302 00232402 00242502 00252602 00262702 00272802 00282902 00292a02 002a2b02 002b2c02 002c2d02 002d2e02 002e2f02 002f3002 00303102 00313202 00323302 00333402 00343502 00353602 00363702 00373802 00383902 00393a02 003a3b02 003b3c02 003c3d02 003d3e02 003e3f02 003f4002 00404102 00414202 00424302 00434402 00444502 00454602 00464702 00474802 00484902 00494a02 004a4b02 004b4c02 004c4d02 004d4e02 004e4f02 004f5002 00505102 00515202 00525302 00535402 00545502 00555602 00565702 00575802 00585902 00595a02 005a5b02 005b5c02 005c5d02 005d5e02 005e5f02 005f6002 00606102 00616202 00626302 00636402 00646502 00656602 00666702 00676802 00686902 00696a02 006a6b02 006b6c02 006c6d02 006d6e02 006e6f02 006f7002 00707102 00717202 00727302 00737402 00747502 00757602 00767702 00777802 00787902 00797a02 007a7b02 007b7c02 007c7d02 007d7e02 007e7f02 007f8002 00808102 00818202 00828302 00838402 00848502 00858602 00868702 00878802 00888902 00898a02 008a8b02 008b8c02 008c8d02 008d8e02 008e8f02 008f9002 00909102 00919202 00929302 00939402 00949502 00959602 00969702 00979802 00989902 00999a02 009a9b02 009b9c02 009c9d02 009d9e02 009e9f02 009fa002 00a0a102 00a1a202 00a2a302 00a3a402 00a4a502 00a5a602 00a6a702 00a7a802 00a8a902 00a9aa02 00aaab02 00abac02 00acad02 00adae02 00aeaf02 00afb002 00b0b102 00b1b202 00b2b302 00b3b402 00b4b502 00b5b602 00b6b702 00b7b802 00b8b902 00b9ba02 00babb02 00bbbc02 00bcbd02 00bdbe02 00bebf02 00bfc002 00c0c102 00c1c202 00c2c302 00c3c402 00c4c502 00c5c602 00c6c702 00c7c802 00c8c902 00c9ca02 00cacb02 00cbcc02 00cccd02 00cdce02 00cecf02 00cfd002 00d0d102 00d1d202 00d2d302 00d3d402 00d4d502 00d5d602 00d6d702 00d7d802 00d83f27 00000100 00d8d802 00d83f27 00000101 00d9d802 00d83f27 00000102 00dad802 00d83f27 00000103 00dbd802 00d83f27 00000104 00d81227 00000000 0000d901 00011e27 0000d9d8 00d83f27 00000105 00d83e27 00000105 0000d903 0000d822 0000d825
 consts fffa000000000081
 atoms "name"
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues
 handlers pics=0
chunk "" flags=0x2 params=0 length=0 max_regs=2 expected=0 ctor=0 spans=2
 code 00000120 00000125
 consts
 atoms
 ics "iterator":0:0:0 "next":0:0:0 "done":0:0:0 "value":0:0:0 "return":0:0:0 "defineProperty":0:0:0
 upvalues 1:260
 handlers pics=0
"#;

#[test]
fn capture_scopes_chunks_match_golden() {
    let mut dump = String::new();
    let mut saw_close = false;
    for (label, source) in CAPTURE_FIXTURES {
        let (chunks, atoms, id) = compile_ast(source).expect("compile fixture");
        writeln!(dump, "fixture {label}").expect("format fixture");
        dump.push_str(&dump_chunks(&chunks, &atoms, id));
        saw_close |= has_close_upvals(&chunks, id);
    }
    let wide = wide_capture_source();
    let (chunks, atoms, id) = compile_ast(&wide).expect("compile wide");
    writeln!(dump, "fixture wide").expect("format fixture");
    dump.push_str(&dump_chunks(&chunks, &atoms, id));
    saw_close |= has_close_upvals(&chunks, id);
    assert_eq!(dump, CAPTURE_SCOPES_GOLDEN);
    assert!(saw_close, "capture fixtures must close upvalues");
}

#[test]
fn uninitialized_let_initializes_to_undefined_at_declaration() {
    assert!(is_undefined("let x; x"));
    assert!(is_undefined("function f() { let x; return x; } f()"));
    assert!(is_undefined("function f() { { let x; return x; } } f()"));
    assert!(is_undefined(
        "function f() { { if (false) x; let x; return x; } } f()"
    ));
    assert!(is_undefined(
        "function f() { const g = () => x; let x; return g(); } f()"
    ));
    assert!(is_undefined("let g = () => x; let x; g()"));
    assert!(is_true(
        "function f() { let x, y; return x === undefined && y === undefined; } f()"
    ));
    assert!(is_true(
        "function f() { var out = []; \
         for (var i = 0; i < 2; i++) { let x; out.push(x === undefined); if (i === 0) x = 5; } \
         return out[0] && out[1]; } f()"
    ));
}

#[test]
fn uninitialized_let_keeps_tdz_before_declaration() {
    assert!(throws_reference_error("x; let x;"));
    assert!(throws_reference_error("{ x; let x; }"));
    assert!(throws_reference_error(
        "function f() { return x; } f(); let x;"
    ));
    assert!(throws_reference_error("function f() { x; let x; } f()"));
    assert!(throws_reference_error("function f() { { x; let x; } } f()"));
    assert!(throws_reference_error("function f() { let x = x; } f()"));
    assert!(throws_reference_error(
        "function f() { const g = () => x; g(); let x; } f()"
    ));
}

#[test]
fn annex_b_block_functions_hoist_and_update_outer_var() {
    assert!(is_true(
        "var init, after; (function() { init = f; { function f() { return 1; } } \
         after = typeof f; }()); init === undefined && after === 'function'"
    ));
    assert!(is_true(
        "var seen; (function() { { function f() { return 1; } } \
         if (true) function f() { return 2; } seen = f(); }()); seen === 2"
    ));
    assert!(is_true(
        "(function() { if (true) function f() { return 3; } return f(); }()) === 3"
    ));
    assert!(is_true(
        "(function() { if (false) function f() {} return typeof f; }()) === 'undefined'"
    ));
}

#[test]
fn annex_b_block_functions_respect_strict_early_errors_and_params() {
    assert!(throws_reference_error(
        "\"use strict\"; { function f() {} } f;"
    ));
    assert!(is_true(
        "(function() { let f = 1; { function f() {} } return f === 1; }())"
    ));
    assert!(is_true(
        "(function() { { function f() { return 1; } { function f() { return 2; } } \
         return f() === 1; } }())"
    ));
    assert!(is_true(
        "(function(f) { { function f() {} } return f === 7; }(7))"
    ));
    assert!(is_true(
        "(function() { try { throw 1; } catch ({ f }) { \
         if (true) function f() {} } return typeof f === 'undefined'; }())"
    ));
    assert!(is_true(
        "(function() { try { throw 1; } catch (f) { \
         if (true) function f() {} } return typeof f === 'function'; }())"
    ));
    assert!(is_true(
        "(function() { let f = 5; if (true) function f() {} return f === 5; }())"
    ));
    assert!(is_true(
        "(function() { var after; if (true) function f() { return 1; } \
         after = f(); var f = 2; return after === 1; }())"
    ));
}

#[test]
fn wide_scope_close_leaves_outer_captured_wide_locals_open() {
    assert!(is_true(&with_wide_locals(
        "let x = 0, get = null, keep, n = 0; \
         while (n < 2) { { let y = n; keep = () => y; } \
         if (get === null) get = () => x; n = n + 1; x = n * 10; } \
         return get() === 20 && keep() === 1;"
    )));
}

#[test]
fn wide_loop_bindings_stay_per_iteration_beside_captured_wide_locals() {
    assert!(is_true(&with_wide_locals(
        "const g = () => v299, fs = []; \
         for (let i = 0; i < 2; i = i + 1) fs.push(() => i); \
         for (const k of ['a', 'b']) fs.push(() => k); \
         return fs.map((f) => f()).join() + g() === '0,1,a,b299';"
    )));
}

#[test]
fn wide_named_function_expressions_reuse_their_name_temps() {
    let pushes: String = (0..64)
        .map(|index| format!("out.push(function f{index}() {{ return f{index}; }});"))
        .collect();
    assert!(is_true(&with_wide_locals(&format!(
        "const g = () => v299, out = []; {pushes} \
         return out.length === 64 && out.every((f) => f() === f) && g() === 299;"
    ))));
}
