// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scope, fusion, verifier, swap, and module regression tests.

use std::cell::RefCell;
use alloc::{format, vec};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use super::super::{
    compile_script, deserialize_chunk, evict_chunk, restore_chunk, serialize_chunk, verify_chunk,
};
use super::compile_module_source;
use crate::atom::AtomTable;
use crate::compiler::bytecode::*;
use crate::compiler::tests::compile_source;
use crate::error::ErrorKind;
use crate::host::CodeStore;
use crate::parser::parse_script;
use crate::value::{ObjectId, Value};
use crate::vm::CallFrame;

fn compile_chunks(source: &str) -> (ChunkArena, AtomTable) {
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    (chunks, atoms)
}

fn bodies(chunks: &ChunkArena) -> Vec<&ChunkBody> {
    let mut out = Vec::new();
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = crate::value::ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|c| c.as_resident()) {
            out.push(body);
        }
    }
    out
}

fn body_named<'a>(chunks: &'a ChunkArena, atoms: &AtomTable, name: &str) -> &'a ChunkBody {
    bodies(chunks)
        .into_iter()
        .find(|b| atoms.resolve(b.name) == Some(name))
        .unwrap_or_else(|| panic!("chunk named {name} not found"))
}

fn has_op(body: &ChunkBody, op: Opcode) -> bool {
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == op {
            return true;
        }
        pc += if decode_op(word) == Opcode::Ext { 2 } else { 1 };
    }
    false
}

fn count_op(body: &ChunkBody, op: Opcode) -> usize {
    let mut count = 0usize;
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == op {
            count += 1;
        }
        pc += if decode_op(word) == Opcode::Ext { 2 } else { 1 };
    }
    count
}

#[test]
fn script_hoists_the_last_declaration_of_each_function() {
    let source = r#"
        var before = f() + g();
        function f() { return 1; }
        function g() { return 2; }
        function \u0066() { return 3; }
        [before, f(), g()].join(',');
    "#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "5,3,2");
}

#[test]
fn destination_driven_assignment_emits_zero_movs() {
    let (chunks, atoms) = compile_chunks("function f(a, b, x) { x = a + b; }");
    let f = body_named(&chunks, &atoms, "f");
    assert_eq!(
        count_op(f, Opcode::Mov),
        0,
        "unexpected Mov in {:?}",
        f.code
    );
    let expected = encode_abc(Opcode::Add, 3, 1, 2);
    assert!(
        f.code.contains(&expected),
        "missing direct Add: {:?}",
        f.code
    );
}

#[test]
fn updates_and_constants_keep_distinct_immediate_operations() {
    let (chunks, atoms) =
        compile_chunks("function f(i){i++;i--;++i;let x=i+1;let y=x-2;let z=y-200;return z;}");
    let f = body_named(&chunks, &atoms, "f");
    assert_eq!(count_op(f, Opcode::UpdateNumeric), 4, "code={:?}", f.code);
    assert_eq!(count_op(f, Opcode::AddIntImm), 1, "code={:?}", f.code);
    assert_eq!(count_op(f, Opcode::BinaryConst), 1, "code={:?}", f.code);
    assert!(!has_op(f, Opcode::Add), "constant add should fuse");
    assert!(!has_op(f, Opcode::Sub), "constant sub should fuse");
}

#[test]
fn delete_name_does_not_read_the_binding_or_invoke_a_getter() {
    let source = r#"
        var x = 1, calls = 0;
        let y = 2;
        Object.defineProperty(globalThis, "getter", {
            get() { calls++; return 1; }, configurable: true
        });
        implicit = 3;
        function f(a) { return [delete a, delete arguments, delete x, delete y].join(); }
        [delete absent, delete getter, calls, delete implicit, typeof implicit, f(4),
         delete NaN, eval("delete x")].join()
    "#;
    assert_eq!(
        crate::eval_fresh(source).unwrap(),
        "true,true,0,true,undefined,false,false,false,false,false,false"
    );
}

#[test]
fn delete_name_uses_the_innermost_with_binding_or_lexical_fallback() {
    let source = r#"
        function f(x) {
            var env = { x: 2 }, remove;
            with (env) { with ({}) { remove = function () { return delete x; }; } }
            var a = remove();
            var b = remove();
            with (env) { var c = delete x; }
            return [a, b, c, x, Object.hasOwn(env, "x")].join();
        }
        f(1)
    "#;
    assert_eq!(
        crate::eval_fresh(source).unwrap(),
        "true,false,false,1,false"
    );
}

#[test]
fn deleting_a_property_distinguishes_nullish_bases_from_optional_chains() {
    let src = r#"
        var log = [], o = { child: { x: 1 } };
        var key = { toString() { log.push("key"); return "x"; } };
        try { delete null[(log.push("expr"), key)]; } catch (e) { log.push(e.name); }
        try { delete (null?.child).x; } catch (e) { log.push(e.name); }
        log.push(delete null?.[log.push("bad")], delete null?.child.x);
        log.push(delete o?.child[key], "x" in o.child);
        log.join()
    "#;
    assert_eq!(
        crate::eval_fresh(src).unwrap(),
        "expr,TypeError,TypeError,true,true,key,true,false"
    );
}

#[test]
fn deleting_virtual_string_properties_respects_strictness() {
    let src = r#"
        var s = "abc";
        var log = [delete s[0], delete s["1"], delete s.length, delete s[3], delete s["01"]];
        try { (function () { "use strict"; delete s[2]; })(); }
        catch (e) { log.push(e.name); }
        log.join()
    "#;
    assert_eq!(
        crate::eval_fresh(src).unwrap(),
        "false,false,false,true,true,TypeError"
    );
}

#[test]
fn compare_jump_fuses_lt_le_eq() {
    for (source, expected) in [
        (
            "function f(a, b) { if (a < b) return 1; return 2; }",
            Opcode::LtJmpFalse,
        ),
        (
            "function f(a, b) { if (a <= b) return 1; return 2; }",
            Opcode::LeJmpFalse,
        ),
        (
            "function f(a, b) { if (a === b) return 1; return 2; }",
            Opcode::EqJmpFalse,
        ),
    ] {
        let (chunks, atoms) = compile_chunks(source);
        let f = body_named(&chunks, &atoms, "f");
        assert!(has_op(f, expected), "missing fused op: {:?}", f.code);
    }
}

#[test]
fn destructuring_reads_after_the_inline_cache_table_is_full() {
    let keys = (0..280)
        .map(|i| format!("p{i}: x"))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        "var o = {{ p279: 3, keep: 4 }}; var {{ {keys}, ...r }} = o; \
         [x, Object.keys(r).join(), r.keep].join()"
    );
    assert_eq!(crate::eval_fresh(&source).unwrap(), "3,keep,4");
}

#[test]
fn far_compare_jump_stays_one_instruction() {
    let mut source = String::from("function f(a, b) { if (a < b) { ");
    for _ in 0..200 {
        source.push_str("a = a + 1; ");
    }
    source.push_str("} return a; }");
    let (chunks, atoms) = compile_chunks(&source);
    let f = body_named(&chunks, &atoms, "f");
    assert!(!has_op(f, Opcode::LtJmpFalse), "expected fallback");
    assert!(!has_op(f, Opcode::Lt) && !has_op(f, Opcode::JmpIfFalse));
    assert_eq!(count_op(f, Opcode::CmpJmp), 1, "code={:?}", f.code);
    verify_chunk(f).expect("fallback verifies");
}

#[test]
fn method_call_uses_call_method_ic_window() {
    let (chunks, atoms) = compile_chunks("function f(o) { return o.m(1, 2); }");
    let f = body_named(&chunks, &atoms, "f");
    let mut found = false;
    for &word in &f.code {
        if decode_op(word) == Opcode::CallMethodIc {
            found = true;
            assert_eq!(decode_b(word), 2, "argc");
            let slot = decode_c(word) as usize;
            let atom = f.ic_atom(slot).expect("ic atom");
            assert_eq!(atoms.resolve(atom), Some("m"));
        }
    }
    assert!(found, "missing CallMethodIc: {:?}", f.code);
    assert!(
        count_op(f, Opcode::Mov) <= 1,
        "unexpected arg copies: {:?}",
        f.code
    );
    assert_eq!(
        count_op(f, Opcode::LoadSmi),
        2,
        "args compiled directly: {:?}",
        f.code
    );
}

#[test]
fn full_cache_tables_do_not_share_literal_transitions_with_assignment() {
    let props = (0..260)
        .map(|i| format!("k{i}: {i}"))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        "var a = {{ x: 1 }}, b = {{ {props} }}, n = 0; \
         var p = {{ set x(v) {{ n += v; }} }}, o = {{ __proto__: p }}; \
         o.x = 5; [a.x, b.k259, n, Object.hasOwn(o, 'x')].join()"
    );
    assert_eq!(crate::eval_fresh(&source).unwrap(), "1,259,5,false");
}

#[test]
fn object_literal_defines_own_properties_without_assignment() {
    let source = "var log = '', p = {}; \
        Object.defineProperty(p, 'x', { set: function (v) { log += 'set'; } }); \
        Object.defineProperty(p, 'y', { value: 0 }); \
        var o = { __proto__: p, x: 2, y: 3 }; \
        [log, o.x, o.y, Object.keys(o).join(), Object.getPrototypeOf(o) === p].join('|')";
    assert_eq!(crate::eval_fresh(source).unwrap(), "|2|3|x,y|true");
}

#[test]
fn object_literal_initializers_bypass_inherited_proxy_traps() {
    let source = r#"
        var log = [];
        var p = new Proxy({}, { set(t, k) { log.push(k); return false; } });
        var o = { __proto__: p, x: 2, m() { return this.x; } };
        var r = [log.length, o.m(), Object.keys(o).join()];
        o.y = 4;
        r.concat(log).join()
    "#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "0,2,x,m,y");
}

#[test]
fn object_literal_proto_syntax_is_not_an_ordinary_set() {
    let source = r#"
        delete Object.prototype.__proto__;
        var a = { "__proto__": null }, b = { __proto__: 3 }, c = { ["__proto__"]: 7 };
        [Object.getPrototypeOf(a) === null, Object.keys(a).length, Object.keys(b).length,
            Object.getPrototypeOf(b) === Object.prototype, c.__proto__].join()
    "#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "true,0,0,true,7");
}

#[test]
fn object_literals_encode_presized_slab_classes() {
    for (source, expected_class) in [
        ("function f() { return {}; }", 2u16),
        ("function f() { return {a: 1}; }", 1),
        ("function f() { return {a: 1, b: 2}; }", 1),
        ("function f() { return {a: 1, b: 2, c: 3}; }", 2),
        ("function f() { return {a: 1, b: 2, c: 3, d: 4}; }", 2),
        ("function f() { return {a: 1, b: 2, c: 3, d: 4, e: 5}; }", 3),
        (
            "function f() { return {a: 1, b: 2, c: 3, d: 4, e: 5, f: 6}; }",
            3,
        ),
        (
            "function f() { return {a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7}; }",
            4,
        ),
    ] {
        let (chunks, atoms) = compile_chunks(source);
        let f = body_named(&chunks, &atoms, "f");
        let word = f
            .code
            .iter()
            .copied()
            .find(|&w| decode_op(w) == Opcode::NewObject)
            .expect("NewObject");
        assert_eq!(decode_bx(word) >> 13, expected_class, "source {source}");
    }
}

#[test]
fn constant_folding_handles_numeric_boolean_and_string_literals() {
    let (chunks, atoms) = compile_chunks(
        "function f() { let a = 2 * 3 + 4; let b = !true; let c = 'x' + 'y'; let d = typeof 1; return a; }",
    );
    let f = body_named(&chunks, &atoms, "f");
    assert!(!has_op(f, Opcode::Mul) && !has_op(f, Opcode::Add));
    assert!(
        f.code
            .iter()
            .any(|&w| decode_op(w) == Opcode::LoadSmi && decode_bx(w) == 10)
    );
    assert!(has_op(f, Opcode::LoadPrim));
    assert!(f.consts.iter().filter(|v| v.is_string()).count() >= 2);
    let _ = atoms;
}

#[test]
fn primitive_string_keys_use_utf16_indices_before_the_prototype() {
    let source = r#"
        String.prototype[0] = "wrong";
        String.prototype["01"] = "inherited";
        var { 0: first, ...r } = "abc";
        var s = "A😀Z";
        [first, r[1], s["0"], s["1"].charCodeAt(0), s["2"].charCodeAt(0), s["01"]].join()
    "#;
    assert_eq!(
        crate::eval_fresh(source).unwrap(),
        "a,b,A,55357,56832,inherited"
    );
}

#[test]
fn tdz_check_only_on_use_before_init() {
    let (chunks, atoms) = compile_chunks("function ok() { let x = 1; return x; }");
    let ok = body_named(&chunks, &atoms, "ok");
    let mut tdz_ok = 0;
    for word in ok.code.windows(2) {
        if decode_op(word[0]) == Opcode::Ext && decode_a(word[0]) == ExtOp::CheckTdz as u8 {
            tdz_ok += 1;
        }
    }
    assert_eq!(tdz_ok, 0, "no TDZ check after init");
    let (chunks, atoms) = compile_chunks("function bad() { { x; let x = 1; } }");
    let bad = body_named(&chunks, &atoms, "bad");
    let mut tdz_bad = 0;
    for word in bad.code.windows(2) {
        if decode_op(word[0]) == Opcode::Ext && decode_a(word[0]) == ExtOp::CheckTdz as u8 {
            tdz_bad += 1;
        }
    }
    assert_eq!(tdz_bad, 1, "pre-init use must check TDZ");
}

fn tdz_checks(body: &ChunkBody) -> usize {
    let mut count = 0;
    for word in body.code.windows(2) {
        if decode_op(word[0]) == Opcode::Ext && decode_a(word[0]) == ExtOp::CheckTdz as u8 {
            count += 1;
        }
    }
    count
}

#[test]
fn parameter_tdz_checks_only_names_read_before_their_parameter() {
    let source = "function prior(a, b = a, ...c) { return b; } function later(a = b, b) {}";
    let (chunks, atoms) = compile_chunks(source);
    assert_eq!(tdz_checks(body_named(&chunks, &atoms, "prior")), 0);
    assert_eq!(tdz_checks(body_named(&chunks, &atoms, "later")), 1);
}

/// Functions that nothing calls early must not cost their variables the checks.
#[test]
fn only_functions_that_may_run_early_keep_the_checks() {
    let bodies = "let y = 1; function a() { return b() } function b() { return y }";
    for (before, expected) in [("", 0), ("a();", 1)] {
        let source = format!("function outer() {{ {before} {bodies} return a() }}");
        let (chunks, atoms) = compile_chunks(&source);
        assert_eq!(tdz_checks(body_named(&chunks, &atoms, "b")), expected);
    }
}

#[test]
fn eval_and_with_poison_only_their_own_function() {
    let source = r#"
        function withEval() { eval("var z = 1"); return 1; }
        function sibling() { return 2; }
        function withStmt(o) { with (o) { return x; } }
        function clean() { return 3; }
    "#;
    let (chunks, atoms) = compile_chunks(source);
    let with_eval = body_named(&chunks, &atoms, "withEval");
    let sibling = body_named(&chunks, &atoms, "sibling");
    let with_stmt = body_named(&chunks, &atoms, "withStmt");
    let clean = body_named(&chunks, &atoms, "clean");
    assert!(with_eval.flags.has(ChunkFlags::HAS_DYNAMIC_ENV));
    assert!(with_stmt.flags.has(ChunkFlags::HAS_DYNAMIC_ENV));
    assert!(!sibling.flags.has(ChunkFlags::HAS_DYNAMIC_ENV));
    assert!(!clean.flags.has(ChunkFlags::HAS_DYNAMIC_ENV));
    let mut root = None;
    for body in bodies(&chunks) {
        if body.name.is_invalid() {
            root = Some(body);
        }
    }
    for body in bodies(&chunks) {
        if atoms.resolve(body.name) == Some("script") {
            root = Some(body);
        }
    }
    assert!(
        !root
            .map(|b| b.flags.has(ChunkFlags::HAS_DYNAMIC_ENV))
            .unwrap_or(false),
        "root must not be poisoned"
    );
}

#[test]
fn upvalue_capture_chains_through_three_levels() {
    let source = "function outer(a) { function mid() { function inner() { return a; } return inner; } return mid; }";
    let (chunks, atoms) = compile_chunks(source);
    let outer = body_named(&chunks, &atoms, "outer");
    let mid = body_named(&chunks, &atoms, "mid");
    let inner = body_named(&chunks, &atoms, "inner");
    assert_eq!(outer.upvalues.len(), 0);
    assert_eq!(mid.upvalues.len(), 1);
    assert!(mid.upvalues[0].is_local);
    assert_eq!(inner.upvalues.len(), 1);
    assert!(!inner.upvalues[0].is_local);
    assert_eq!(inner.upvalues[0].index, 0);
    assert!(has_op(inner, Opcode::GetUpval));
}

#[test]
fn object_rest_uses_intrinsics_and_defines_own_data() {
    let source = r#"
        var log = [], marker = {};
        var src = { ["__proto__"]: marker, x: 1, y: 2 };
        Object.defineProperty(Object.prototype, "y", { set(v) { log.push("setter"); } });
        Reflect.ownKeys = function () { log.push("keys"); return []; };
        Object.getOwnPropertyDescriptor = function () { log.push("desc"); };
        var { x, ...r } = src;
        [x, r.y, r.__proto__ === marker, Object.getPrototypeOf(r) === Object.prototype,
         Object.hasOwn(r, "y"), log.length].join()
    "#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "1,2,true,true,true,0");
}

#[test]
fn object_rest_excludes_before_descriptor_lookup_and_rechecks_after_getters() {
    let source = r#"
        var log = [], s = Symbol(), k = { [Symbol.toPrimitive]() { log.push("key"); return s; } };
        var data = { [s]: 7, get a() { delete this.b; return 1; }, b: 2 };
        var p = new Proxy(data, {
            getOwnPropertyDescriptor(o, name) {
                log.push(name === s ? "symbol" : name);
                return Reflect.getOwnPropertyDescriptor(o, name);
            }
        });
        var v, r;
        ({ [k]: v, ...r } = p);
        [v, r.a, Object.hasOwn(r, "b"), Object.hasOwn(r, s), log.join()].join("|")
    "#;
    assert_eq!(
        crate::eval_fresh(source).unwrap(),
        "7|1|false|false|key,a,b"
    );
}

#[test]
fn object_rest_keeps_string_units_and_rejects_null() {
    let source = r#"
        var { 0: first, ...r } = "abc";
        var { ...whole } = "xyz";
        var error = "";
        try { ({ ...r } = null); } catch (e) { error = e.name; }
        [Object.keys(r).join(), r[1], r[2], whole[0], error].join("|")
    "#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "1,2|b|c|x|TypeError");
}

#[test]
fn module_compiles_and_verifies() {
    let (chunks, id) = compile_module_source(
        "import def from 'm.js'; export const y = 1; export default function f() {} await y;",
    )
    .expect("module compile");
    let body = chunks.get(id).and_then(|c| c.as_resident()).expect("body");
    verify_chunk(body).expect("verify module");
}

#[test]
fn verifier_rejects_a_missing_generator_return_path() {
    let (chunks, atoms) = compile_chunks("function* f() { try { yield 1; } finally { done(); } }");
    let mut body = body_named(&chunks, &atoms, "f").clone();
    verify_chunk(&body).expect("generator verifies");
    let pc = body
        .code
        .iter()
        .position(|&word| decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::Yield as u8)
        .expect("yield");
    assert_ne!(decode_bx(body.code[pc]) & YIELD_RETURN_PATH, 0);
    body.code[pc + 2] = encode_abx(Opcode::Mov, 0, 0);
    assert!(verify_chunk(&body).is_err());
}

#[test]
fn verifier_rejects_corrupted_register_const_ic_jump_and_handler() {
    let (chunks, atoms) =
        compile_chunks("function f(o) { try { return o.x + o.y; } catch (e) { return e; } }");
    let base = body_named(&chunks, &atoms, "f").clone();
    verify_chunk(&base).expect("baseline verifies");

    let mut bad_reg = base.clone();
    let ad = bad_reg
        .code
        .iter()
        .position(|&w| decode_op(w) == Opcode::Add)
        .expect("Add");
    bad_reg.code[ad] = encode_abc(Opcode::Add, 200, 1, 2);
    assert_eq!(
        verify_chunk(&bad_reg).unwrap_err().kind,
        ErrorKind::InternalError
    );

    let mut bad_const = base.clone();
    let lc = bad_const
        .code
        .iter()
        .position(|&w| decode_op(w) == Opcode::LoadConst)
        .unwrap_or(0);
    bad_const.code[lc] = encode_abx(Opcode::LoadConst, 0, 999);
    assert!(verify_chunk(&bad_const).is_err());

    let mut bad_ic = base.clone();
    let gp = bad_ic
        .code
        .iter()
        .position(|&w| decode_op(w) == Opcode::GetPropIc)
        .expect("GetPropIc");
    bad_ic.code[gp] = encode_abc(
        Opcode::GetPropIc,
        decode_a(bad_ic.code[gp]),
        decode_b(bad_ic.code[gp]),
        250,
    );
    assert!(verify_chunk(&bad_ic).is_err());

    let mut bad_jump = base.clone();
    let jmp = bad_jump
        .code
        .iter()
        .position(|&w| decode_op(w) == Opcode::Jmp)
        .expect("Jmp");
    bad_jump.code[jmp] = encode_sjx(Opcode::Jmp, 9_000_000);
    assert!(verify_chunk(&bad_jump).is_err());

    let mut bad_handler = base.clone();
    bad_handler.handlers_mut()[0].handler_pc = (bad_handler.code.len() + 1) as u32;
    assert!(verify_chunk(&bad_handler).is_err());

    let mut bad_span = base;
    let mut spans = bad_span.spans.unpack();
    spans.pop();
    bad_span.set_spans(&spans);
    assert!(verify_chunk(&bad_span).is_err());
}

#[test]
fn verifier_rejects_bad_upvalue_and_child_chunk_indices() {
    let (chunks, atoms) =
        compile_chunks("function outer(a) { function inner() { return a; } return inner; }");
    let inner = body_named(&chunks, &atoms, "inner").clone();
    let mut bad_up = inner.clone();
    let gu = bad_up
        .code
        .iter()
        .position(|&w| decode_op(w) == Opcode::GetUpval)
        .expect("GetUpval");
    bad_up.code[gu] = encode_abx(Opcode::GetUpval, decode_a(bad_up.code[gu]), 77);
    assert!(verify_chunk(&bad_up).is_err());

    let outer = body_named(&chunks, &atoms, "outer").clone();
    let mut bad_child = outer;
    let mut found = false;
    let mut pc = 0usize;
    while pc < bad_child.code.len() {
        if decode_op(bad_child.code[pc]) == Opcode::Ext
            && decode_a(bad_child.code[pc]) == ExtOp::NewClosure as u8
        {
            bad_child.code[pc + 1] = 4242;
            found = true;
            break;
        }
        pc += if decode_op(bad_child.code[pc]) == Opcode::Ext {
            2
        } else {
            1
        };
    }
    assert!(found);
    assert!(verify_chunk(&bad_child).is_err());
}

struct MemStore {
    min: usize,
    entries: RefCell<Vec<Option<Vec<u8>>>>,
    puts: RefCell<usize>,
    releases: RefCell<usize>,
}

impl MemStore {
    fn new(min: usize) -> Self {
        Self {
            min,
            entries: RefCell::new(Vec::new()),
            puts: RefCell::new(0),
            releases: RefCell::new(0),
        }
    }
}

impl CodeStore for MemStore {
    fn min_bytes(&self) -> usize {
        self.min
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.borrow_mut();
        entries.push(Some(bytes.to_vec()));
        *self.puts.borrow_mut() += 1;
        Some(entries.len() as u32)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.borrow();
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        if offset + len > bytes.len() {
            return false;
        }
        out.clear();
        out.extend_from_slice(&bytes[offset..offset + len]);
        true
    }

    fn release(&self, _key: u32, _len: usize) {
        *self.releases.borrow_mut() += 1;
    }
}

#[test]
fn swap_roundtrip_determinism_and_crc_corruption() {
    let (chunks, atoms, id) =
        compile_source("function f(a, b) { if (a < b) return a + 1; return { x: b }; } f(1, 2);")
            .expect("compile");
    let body = chunks.get(id).and_then(|c| c.as_resident()).expect("body");
    let bytes = serialize_chunk(body);
    assert_eq!(
        bytes,
        serialize_chunk(body),
        "serialization must be deterministic"
    );
    let decoded = deserialize_chunk(&bytes).expect("decode");
    assert_eq!(decoded.name, body.name);
    assert_eq!(decoded.flags.0, body.flags.0 & !ChunkFlags::SCAN_MASK);
    assert_eq!(decoded.param_count, body.param_count);
    assert_eq!(decoded.max_regs, body.max_regs);
    assert_eq!(decoded.code, body.code);
    assert_eq!(
        decoded
            .consts
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
        body.consts.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    );
    assert_eq!(decoded.atoms(), body.atoms());
    assert_eq!(decoded.ic_count(), body.ic_count());
    assert_eq!(decoded.upvalues, body.upvalues);
    assert_eq!(decoded.handlers(), body.handlers());
    assert_eq!(decoded.child_chunks(), body.child_chunks());
    assert_eq!(decoded.spans, body.spans);
    verify_chunk(&decoded).expect("decoded verifies");

    let mut corrupt = bytes.clone();
    corrupt[0] ^= 0x5A;
    let err = deserialize_chunk(&corrupt).expect_err("magic must reject corruption");
    assert_eq!(err.kind, ErrorKind::InternalError);
    let truncated = &bytes[..bytes.len() - 3];
    assert_eq!(
        deserialize_chunk(truncated).expect_err("truncated").kind,
        ErrorKind::InternalError
    );
    let _ = atoms;
}

#[test]
fn swap_preserves_heap_constants_across_collection() {
    let mut vm = crate::vm::Vm::new();
    let store = MemStore::new(1);
    let text = vm.heap.strings.intern_str("swapped literal");
    let integer = vm.heap.alloc_bigint(123.into());
    let id = vm.register_chunk(VerifiedChunkBody::verified_for_test(ChunkBody {
        code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
        consts: vec![Value::from_string(text), Value::from_bigint(integer)],
        ..ChunkBody::default()
    }));
    assert!(evict_chunk(&mut vm.chunks, &[], id, &store).expect("evict"));
    vm.collect_garbage(&mut crate::DefaultHost);
    restore_chunk(&mut vm.chunks, id, &store).expect("restore");
    assert_eq!(vm.heap.bigint(integer), Some(&123.into()));
    assert_eq!(
        vm.heap.strings.to_rust_string_lossy(text),
        "swapped literal"
    );
}

#[test]
fn swap_preserves_atom_ids_until_restore() {
    let mut vm = crate::vm::Vm::new();
    let store = MemStore::new(1);
    let name = vm.atoms.intern("swappedFunction");
    let binding = vm.atoms.intern("swappedBinding");
    let property = vm.atoms.intern("swappedProperty");
    let unused = vm.atoms.intern("unrelated");
    let id = vm
        .chunks
        .push(VerifiedChunkBody::verified_for_test(ChunkBody {
            name,
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ic_atoms: Box::from([property]),
            cold: ChunkBody::pack_cold(
                vec![binding],
                Box::default(),
                Vec::new(),
                Box::default(),
                Box::default(),
                0,
            ),
            ..ChunkBody::default()
        }));
    assert!(evict_chunk(&mut vm.chunks, &[], id, &store).expect("evict"));
    vm.reclaim_atoms(0);
    assert_eq!(vm.atoms.resolve(unused), None);
    restore_chunk(&mut vm.chunks, id, &store).expect("restore");
    assert_eq!(vm.atoms.resolve(name), Some("swappedFunction"));
    assert_eq!(vm.atoms.resolve(binding), Some("swappedBinding"));
    assert_eq!(vm.atoms.resolve(property), Some("swappedProperty"));
}

#[test]
fn swap_evict_restore_pin_guard_and_corruption_error() {
    let (mut chunks, _, id) =
        compile_source("function f(a) { let x = a + 1; return x * 2; } f(3);").expect("compile");
    let store = MemStore::new(1);
    let running = CallFrame::new(
        id,
        ObjectId::from_raw(1).expect("object"),
        0,
        0,
        0,
        0,
        0,
        u16::MAX,
        1,
        0,
        0,
        0,
    );
    assert!(!evict_chunk(&mut chunks, &[running], id, &store).expect("pinned evict"));
    assert_eq!(*store.puts.borrow(), 0);
    assert!(evict_chunk(&mut chunks, &[], id, &store).expect("evict"));
    assert!(*store.puts.borrow() >= 1);
    assert!(chunks.get(id).and_then(|c| c.as_resident()).is_none());
    restore_chunk(&mut chunks, id, &store).expect("restore");
    assert!(chunks.get(id).and_then(|c| c.as_resident()).is_some());
    assert_eq!(*store.releases.borrow(), 1);
    restore_chunk(&mut chunks, id, &store).expect("resident restore is no-op");

    let small = MemStore::new(usize::MAX);
    assert!(!evict_chunk(&mut chunks, &[], id, &small).expect("below min_bytes"));
    assert_eq!(*small.puts.borrow(), 0);

    let missing = MemStore::new(1);
    assert!(evict_chunk(&mut chunks, &[], id, &missing).expect("evict2"));
    missing.entries.borrow_mut().clear();
    let err = restore_chunk(&mut chunks, id, &missing).expect_err("missing bytes");
    assert_eq!(err.kind, ErrorKind::InternalError);

    restore_chunk(&mut chunks, id, &store).expect("restore from original store");
    let corrupt = MemStore::new(1);
    assert!(evict_chunk(&mut chunks, &[], id, &corrupt).expect("evict3"));
    if let Some(Some(bytes)) = corrupt.entries.borrow_mut().first_mut() {
        bytes[0] ^= 0xFF;
    }
    let err = restore_chunk(&mut chunks, id, &corrupt).expect_err("corrupt bytes");
    assert_eq!(err.kind, ErrorKind::InternalError);
}

#[test]
fn code_that_comes_back_can_be_called_again() {
    let mut engine = crate::Engine::new().expect("engine");
    let source = "function f(a) { return a + 1 } var g = () => f(2); g() + g()";
    assert_eq!(engine.eval_script(source).expect("calls"), "6");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("f");
    let closure = vm.global_binding(atom).expect("f").value.as_object();
    let id = crate::vm::upvalue::closure_chunk(vm.heap.header(closure.expect("function")))
        .expect("chunk");
    let store = MemStore::new(1);
    assert!(evict_chunk(&mut vm.chunks, &vm.frames, id, &store).expect("evict"));
    let error = engine.eval_script("g()").expect_err("evicted code");
    assert_eq!(error.message, "chunk is not resident");
    restore_chunk(&mut engine.realm_mut().vm.chunks, id, &store).expect("restore");
    assert_eq!(engine.eval_script("g() + g()").expect("restored"), "6");
}

#[test]
fn name_and_length_survive_eviction() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "function target(a, b) { return a + b } target(1, 2); \
             var bound = target.bind(null, 1); 0",
        )
        .expect("define");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("target");
    let target = vm
        .global_binding(atom)
        .expect("target")
        .value
        .as_object()
        .expect("function");
    let header = vm.heap.header(target);
    assert_eq!(header.flags & crate::builtins::object::CLOSURE_META_FLAG, 0);
    let chunk = crate::vm::upvalue::closure_chunk(header).expect("chunk");
    let store = MemStore::new(1);
    assert!(evict_chunk(&mut vm.chunks, &vm.frames, chunk, &store).expect("evict"));
    assert_eq!(
        engine
            .eval_script("bound.name + '|' + bound.length")
            .expect("bound"),
        "bound target|1"
    );
    assert_eq!(
        engine
            .eval_script("target.name + '|' + target.length")
            .expect("target"),
        "target|2"
    );
}

#[test]
fn compiles_module_and_script_with_globals() {
    let (chunks, atoms, _) =
        compile_source("var g = 1 + 2; function h() { return g; } h();").expect("script");
    let h = body_named(&chunks, &atoms, "h");
    assert!(has_op(h, Opcode::GetGlobalIc));
    let _ = parse_script("let q = 1;", &mut AtomTable::new(), false).expect("parse");
    let _ = Value::UNDEFINED;
    let _ = compile_script;
    let _ = parse_module_used();
}

fn parse_module_used() -> bool {
    true
}

#[test]
fn for_var_head_sets_has_var_for_all_loop_forms() {
    let classic = crate::eval_fresh(
        "\"use strict\"; function f() { for (var i = 0; i < 3; i++) {} return i; } f()",
    )
    .expect("classic for var");
    assert_eq!(classic, "3");
    let for_in = crate::eval_fresh(
        "\"use strict\"; function f() { for (var k in { a: 1 }) {} return k; } f()",
    )
    .expect("for-in var");
    assert_eq!(for_in, "a");
    let for_of =
        crate::eval_fresh("\"use strict\"; function f() { for (var x of [7]) {} return x; } f()")
            .expect("for-of var");
    assert_eq!(for_of, "7");
    let lexical = crate::eval_fresh(
        "\"use strict\"; function f() { let out = 0; for (let i = 0; i < 3; i++) { out += i; } return out; } f()",
    )
    .expect("let loop control");
    assert_eq!(lexical, "3");
}

#[test]
fn optional_catch_binding_compiles_without_panic() {
    let got = crate::eval_fresh("function f() { try { throw 1; } catch { return 42; } } f()")
        .expect("optional catch");
    assert_eq!(got, "42");
    let bound = crate::eval_fresh("function f() { try { throw 7; } catch (e) { return e; } } f()")
        .expect("bound catch");
    assert_eq!(bound, "7");
}

#[test]
fn rest_params_survive_default_parameter_evaluation() {
    let got = crate::eval_fresh(
        "((a = 1, ...r) => a + ':' + r.length + ':' + r[0] + ':' + r[1])(undefined, 2, 3)",
    )
    .expect("arrow default rest");
    assert_eq!(got, "1:2:2:3");
    let provided = crate::eval_fresh("((a = 1, ...r) => a + ':' + r.length + ':' + r[0])(5, 2, 3)")
        .expect("defined default");
    assert_eq!(provided, "5:2:2");
}

#[test]
fn call_assignment_targets_throw_reference_error_at_runtime() {
    for (source, expected_log) in [
        (
            "var log=[]; function f(){log.push('f')} function g(){log.push('g')} \
          try { f() = g(); } catch (e) { log.push(e.name); } log.join(',')",
            "f,ReferenceError",
        ),
        (
            "var log=[]; function f(){log.push('f')} function g(){log.push('g')} \
          try { f() += g(); } catch (e) { log.push(e.name); } log.join(',')",
            "f,ReferenceError",
        ),
        (
            "var log=[]; function f(){log.push('f'); return {valueOf(){log.push('v'); return 1}}} \
          try { f()++; } catch (e) { log.push(e.name); } log.join(',')",
            "f,ReferenceError",
        ),
        (
            "var log=[]; function f(){log.push('f'); return {valueOf(){log.push('v'); return 1}}} \
          try { ++f(); } catch (e) { log.push(e.name); } log.join(',')",
            "f,ReferenceError",
        ),
        (
            "var log=[]; function f(){log.push('f')} \
          try { for (f() in {a:1}) {} } catch (e) { log.push(e.name); } log.join(',')",
            "f,ReferenceError",
        ),
        (
            "var log=[]; function f(){log.push('f')} \
          try { for (f() of [1]) { log.push('body'); } } catch (e) { log.push(e.name); } log.join(',')",
            "f,ReferenceError",
        ),
        (
            "var log=[]; function f(){log.push('f')} \
          try { for (f() in {}) {} } catch (e) { log.push(e.name); } \
          try { for (f() of []) {} } catch (e) { log.push(e.name); } log.join(',')",
            "",
        ),
    ] {
        assert_eq!(crate::eval_fresh(source).unwrap(), expected_log, "{source}");
    }
    for source in [
        "function f(){} f() &&= 1",
        "function f(){} f() ||= 1",
        "function f(){} f() ??= 1",
        "function f(){} [f()] = [1]",
        "function f(){} ({x: f()} = {x: 1})",
        "\"use strict\"; function f(){} f() = 1",
        "\"use strict\"; function f(){} f() += 1",
        "\"use strict\"; function f(){} f()++",
        "\"use strict\"; function f(){} ++f()",
        "\"use strict\"; function f(){} for (f() in {}) {}",
        "\"use strict\"; function f(){} for (f() of []) {}",
        "\"use strict\"; function f(){} (f()) = 1",
    ] {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, ErrorKind::SyntaxError, "{source}");
    }
    compile_module_source("function f(){} f() = 1;").expect_err("strict module call target");
    compile_module_source("function f(){} f()++;").expect_err("strict module call update");
}

#[test]
fn deep_unary_chain_compiles_and_runs() {
    let source = format!("{}0", "!".repeat(520));
    assert_eq!(crate::eval_fresh(&source).unwrap(), "false");
    let multiline = format!("{}0", "!\n".repeat(520));
    assert_eq!(crate::eval_fresh(&multiline).unwrap(), "false");
}

#[test]
fn a_parameter_default_names_its_function() {
    let source = "[(function (p = function () {}) { return p.name; })(), \
         ((p = () => 1) => p.name)(), ({ m(p = class {}) { return p.name; } }).m(), \
         (function (p = function own() {}) { return p.name; })(), \
         (function (p = (0, function () {})) { return p.name; })(), \
         (function (p = class { static name = 's'; }) { return p.name; })()].join()";
    assert_eq!(crate::eval_fresh(source).expect("names"), "p,p,p,own,,s");
}
