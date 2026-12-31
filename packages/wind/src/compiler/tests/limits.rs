// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deep-input compiler tests: long jumps, long chains, large scopes, and deep nesting.

use std::thread;
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, Opcode, encode_abci, encode_abx};
use crate::compiler::emit::{Compiler, Fixup, FixupKind};
use crate::compiler::{compile_script, resolve_jumps, verify_chunk};
use crate::error::{ErrorKind, Span};
use crate::heap::Heap;
use crate::parser::parse_script;

const DEEP_STACK: usize = 1024 * 1024;
const NESTING_TEST_STACK: usize = 4 * 1024 * 1024;

fn run_on_stack<T: Send + 'static>(stack_size: usize, f: impl FnOnce() -> T + Send + 'static) -> T {
    thread::Builder::new()
        .stack_size(stack_size)
        .spawn(f)
        .expect("spawn deep thread")
        .join()
        .expect("deep thread panicked")
}

fn run_deep<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    run_on_stack(DEEP_STACK, f)
}

fn verify_chunks(chunks: &ChunkArena) -> Result<(), String> {
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = crate::value::ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) {
            verify_chunk(body).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn compile_deep(source: String) -> Result<usize, String> {
    compile_on_stack(DEEP_STACK, source)
}

fn compile_on_stack(stack_size: usize, source: String) -> Result<usize, String> {
    run_on_stack(stack_size, move || {
        let mut atoms = AtomTable::new();
        let program = parse_script(&source, &mut atoms, false).map_err(|e| e.to_string())?;
        let mut heap = Heap::new();
        let mut chunks = ChunkArena::new();
        compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)
            .map_err(|e| e.to_string())?;
        verify_chunks(&chunks)?;
        let mut words = 0usize;
        for index in 1..=chunks.len() {
            let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
            let id = crate::value::ChunkId::new(raw);
            if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) {
                words += body.code.len();
            }
        }
        Ok(words)
    })
}

fn run_deep_source(source: String) -> String {
    run_deep(move || super::run_with(&source, false).expect("deep script result"))
}

fn with_test_ctx(f: impl FnOnce(&mut Compiler<'_>)) {
    let arena = crate::parser::ast::AstArena::new();
    let mut heap = Heap::new();
    let mut atoms = AtomTable::new();
    let mut chunks = ChunkArena::new();
    let mut compiler = Compiler::new(
        &arena,
        &arena.strings,
        &mut heap,
        &mut atoms,
        &mut chunks,
        false,
    );
    compiler.push_func(None, false, false, Atom::INVALID);
    f(&mut compiler);
}

#[test]
fn switch_loop_and_if_values_are_unchanged() {
    assert_eq!(
        crate::eval_fresh("let x=0; switch(3){case 0:x=1;break;case 3:x=7;break;default:x=9;} x")
            .expect("switch"),
        "7"
    );
    assert_eq!(
        crate::eval_fresh("let x=0; for(let i=0;i<100000;i++){ if(i===50000){x=2;break;} } x")
            .expect("loop"),
        "2"
    );
    assert_eq!(
        crate::eval_fresh("function f(a){if(a)return 1;else return 2;} f(true)+f(false)")
            .expect("if"),
        "3"
    );
}

fn large_switch_source(cases: usize) -> String {
    let mut source = String::from("let x=0;switch(3){");
    for i in 0..cases {
        source.push_str(&format!("case {i}:x={i};break;"));
    }
    source.push_str("default:x=9;}x");
    source
}

#[test]
fn deep_switches_compile_and_verify_on_a_small_stack() {
    for cases in [30_000usize, 70_000] {
        let source = large_switch_source(cases);
        compile_deep(source).unwrap_or_else(|error| panic!("switch {cases}: {error}"));
    }
}

#[test]
fn far_conditional_jumps_keep_their_result() {
    let mut body = String::from("x = 7;");
    for _ in 0..40_000 {
        body.push_str("x = x + 1;");
    }
    let fused_true = format!("let x=0; if (0 < 1) {{ {body} }} else {{ x = 9; }} x");
    assert_eq!(run_deep_source(fused_true), "40007");
    let fused_false = format!("let x=0; if (0 > 1) {{ {body} }} else {{ x = 9; }} x");
    assert_eq!(run_deep_source(fused_false), "9");
    let plain_true = format!("let x=0; let c=true; if (c) {{ {body} }} else {{ x = 9; }} x");
    assert_eq!(run_deep_source(plain_true), "40007");
    let words = compile_deep(format!("let x=0; if (0 < 1) {{ {body} }} x")).expect("compile");
    assert!(
        words > 32767,
        "far jump needs a 24-bit expansion, got {words} words"
    );
}

#[test]
fn jumps_within_range_do_not_expand() {
    with_test_ctx(|compiler| {
        let f = compiler.ctx_mut();
        f.code = vec![0, 0, 0];
        f.spans = crate::compiler::bytecode::SpanWriter::from_slice(&[Span::default(); 3]);
        f.labels.push(Some(2));
        f.fixups.push(Fixup {
            pc: 0,
            label: 0,
            kind: FixupKind::Fused {
                op: Opcode::LtJmpFalse,
                a: 3,
                b: 4,
            },
        });
        resolve_jumps(f)
            .map_err(|e| e.into_inner().to_string())
            .expect("resolve fused");
        assert_eq!(f.code.len(), 3);
        assert_eq!(f.code[0], encode_abci(Opcode::LtJmpFalse, 3, 4, 1));
    });
    with_test_ctx(|compiler| {
        let f = compiler.ctx_mut();
        f.code = vec![0, 0, 0];
        f.spans = crate::compiler::bytecode::SpanWriter::from_slice(&[Span::default(); 3]);
        f.labels.push(Some(2));
        f.fixups.push(Fixup {
            pc: 0,
            label: 0,
            kind: FixupKind::Rel16 {
                op: Opcode::JmpIfFalse,
                a: 3,
            },
        });
        resolve_jumps(f)
            .map_err(|e| e.into_inner().to_string())
            .expect("resolve rel16");
        assert_eq!(f.code.len(), 3);
        assert_eq!(f.code[0], encode_abx(Opcode::JmpIfFalse, 3, 1));
    });
}

fn many_locals_source(count: usize, captured: bool) -> String {
    let mut source = String::from("function f(){");
    for i in 0..count {
        source.push_str(&format!("let a{i}={i};"));
    }
    if captured {
        source.push_str("return ()=>[");
        for i in 0..count {
            if i > 0 {
                source.push(',');
            }
            source.push_str(&format!("a{i}"));
        }
        source.push_str(&format!("];}}f()()[{}]", count - 1));
    } else {
        source.push_str(&format!("return a{};}}f()", count - 1));
    }
    source
}

#[test]
fn ten_thousand_locals_and_captured_variables_compile_and_run() {
    for captured in [false, true] {
        let source = many_locals_source(10_000, captured);
        assert_eq!(run_deep_source(source), "9999", "captured={captured}");
    }
}

#[test]
fn seventy_thousand_locals_still_rejects_as_internal_error() {
    const COUNT: usize = 70_000;
    for captured in [false, true] {
        let source = many_locals_source(COUNT, captured);
        let (error, decl_scans, ref_scans) = run_deep(move || {
            let decl_before = crate::counters::total(crate::counters::Event::DeclScan);
            let ref_before = crate::counters::total(crate::counters::Event::RefScan);
            let mut atoms = AtomTable::new();
            let error = parse_script(&source, &mut atoms, false)
                .map_err(|e| e.to_string())
                .and_then(|program| {
                    let mut heap = Heap::new();
                    let mut chunks = ChunkArena::new();
                    compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)
                        .map_err(|e| e.to_string())
                })
                .expect_err("local limit");
            (
                error,
                crate::counters::total(crate::counters::Event::DeclScan)
                    .saturating_sub(decl_before),
                crate::counters::total(crate::counters::Event::RefScan).saturating_sub(ref_before),
            )
        });
        assert_eq!(error, "InternalError: too many local variables in function");
        assert!(
            decl_scans <= 1_024,
            "captured={captured}: decl scope linear scans {decl_scans}"
        );
        assert!(
            ref_scans <= 1_024,
            "captured={captured}: refscan linear scans {ref_scans}"
        );
    }
}

#[test]
fn duplicate_names_and_annex_b_behavior_are_unchanged() {
    let error = crate::eval_fresh("let a=1; let a=2;").expect_err("duplicate lexical");
    assert_eq!(error.kind, ErrorKind::SyntaxError);
    assert_eq!(error.message, "Identifier 'a' has already been declared");
    assert_eq!(
        crate::eval_fresh("function f(){return 1} function f(){return 2} f()").expect("sloppy"),
        "2"
    );
    assert_eq!(
        crate::eval_fresh("function h(){ { function g(){} } return typeof g; } h()")
            .expect("annex b"),
        "function"
    );
    assert_eq!(
        crate::eval_fresh("function k(){ { function g(){return 7} } return g(); } k()")
            .expect("annex b call"),
        "7"
    );
    assert_eq!(
        crate::eval_fresh("function t(){ try { x; } catch (e) { return e.name; } let x=1; } t()")
            .expect("tdz"),
        "ReferenceError"
    );
}

fn parse_deep_source(source: String) -> Result<(), String> {
    run_deep(move || {
        let mut atoms = AtomTable::new();
        parse_script(&source, &mut atoms, false)
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
}

#[test]
fn long_addition_chains_parse_and_validate_on_a_small_stack() {
    let sum = format!("{}1", "1+".repeat(70_000));
    parse_deep_source(sum).expect("70k sum parse");
    let adds = format!("{}a", "a+".repeat(30_000));
    parse_deep_source(adds.clone()).expect("30k add parse");
    run_deep(move || {
        let mut atoms = AtomTable::new();
        let program = parse_script(&adds, &mut atoms, false).expect("parse");
        let stmt = program.statements()[0];
        let expr = match &program.arena.stmt(stmt).kind {
            crate::parser::ast::StmtKind::Expr { expr } => *expr,
            _ => panic!("expected expression statement"),
        };
        let atom_a = atoms.intern("a");
        let atom_b = atoms.intern("b");
        let eval_atom = atoms.intern("eval");
        assert!(crate::compiler::scope::expr_references_any(
            &program.arena,
            expr,
            &[atom_a],
            eval_atom
        ));
        assert!(!crate::compiler::scope::expr_references_any(
            &program.arena,
            expr,
            &[atom_b],
            eval_atom
        ));
    });
}

#[test]
fn constant_folding_and_early_errors_still_work() {
    let (chunks, _, id) = super::compile_source("1+1").expect("compile");
    let body = chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("resident");
    let folded = body.code.iter().any(|&word| {
        crate::compiler::bytecode::decode_op(word) == Opcode::LoadSmi
            && crate::compiler::bytecode::decode_bx(word) == 2
    });
    assert!(folded, "1+1 folds to LoadSmi 2");
    let error = parse_deep_source("function bad(){return (1;}".to_owned()).unwrap_err();
    assert!(error.starts_with("SyntaxError"), "got {error}");
    let error = parse_deep_source("let a=1; let a=2;".to_owned()).unwrap_err();
    assert!(
        error.contains("Identifier 'a' has already been declared"),
        "got {error}"
    );
}

#[test]
fn long_arithmetic_string_and_logical_chains_compile_and_run() {
    let sum = format!("{}1", "1+".repeat(70_000));
    assert_eq!(run_deep_source(sum), "70001");
    let string_sum = format!("var x=1; (x{}).length", "+'a'".repeat(70_000));
    assert_eq!(run_deep_source(string_sum), "70001");
    let logical = format!("false{}", " && a".repeat(10_000));
    assert_eq!(run_deep_source(logical), "false");
    for count in [10_000usize, 70_000] {
        compile_deep(format!("a{}", ".a".repeat(count)))
            .unwrap_or_else(|error| panic!("member {count}: {error}"));
        compile_deep(format!("{}1", "1+".repeat(count)))
            .unwrap_or_else(|error| panic!("binary {count}: {error}"));
    }
}

#[test]
fn logical_chains_assigned_to_a_local_compile_and_run() {
    let cases = [
        ("||", "1", "1"),
        ("||", "0", "1"),
        ("||", "null", "1"),
        ("&&", "1", "1"),
        ("&&", "0", "0"),
        ("&&", "null", "null"),
        ("??", "1", "1"),
        ("??", "0", "0"),
        ("??", "null", "1"),
    ];
    for (op, input, expected) in cases {
        for count in 1..=3 {
            let chain = format!("{op}1").repeat(count);
            let source = format!("function f(a){{let x;x=a{chain};return x}}f({input})");
            assert_eq!(run_deep_source(source), expected, "{op} {count} {input}");
        }
    }
    for (op, input) in [("||", "0"), ("&&", "1"), ("??", "null")] {
        let chain = format!("{op}1").repeat(50_000);
        let source = format!("function f(a){{let x;x=a{chain};return x}}f({input})");
        assert_eq!(run_deep_source(source), "1", "{op}");
    }
}

#[test]
fn long_unary_and_exponent_chains_run_and_deep_nesting_still_errors() {
    for (source, expected) in [
        (format!("{}1", "!".repeat(5000)), "true"),
        (format!("{}1", "1 ** ".repeat(5000)), "1"),
    ] {
        assert_eq!(run_deep_source(source), expected);
    }
    let exp_deep = format!("{}1", "1 ** ".repeat(66_000));
    let error = run_on_stack(NESTING_TEST_STACK, move || {
        let error = crate::eval_fresh(&exp_deep).expect_err("deep exp");
        error.message.to_string()
    });
    assert!(error.contains("too many local variables"), "got {error}");
}

#[test]
fn a_long_unary_chain_that_throws_keeps_the_old_value() {
    let chain = "- ".repeat(41);
    let source = format!("let x = 1n; try {{ x = + {chain}x }} catch {{}} x === 1n");
    assert_eq!(run_deep_source(source), "true");
}

#[test]
fn long_chains_do_not_write_partial_results() {
    for source in [
        "let x = 1n; try { x = + -x } catch {} x === 1n",
        "let x = 1n; let o = { valueOf() { return 2n; } }; try { x = + -o } catch {} x === 1n",
        "let x = 1n; let o = { valueOf() { throw new Error('boom'); } }; try { x = !~o } catch {} x === 1n",
    ] {
        assert_eq!(crate::eval_fresh(source).expect(source), "true", "{source}");
    }
    let mut chain = String::from("x = ");
    for i in 0..40 {
        if i == 20 {
            chain.push_str("o ** ");
        } else {
            chain.push_str("1 ** ");
        }
    }
    chain.push('1');
    let source = format!(
        "let x = 1n; let o = {{ valueOf() {{ throw new Error('boom'); }} }}; \
         try {{ {chain}; }} catch {{}} x === 1n"
    );
    assert_eq!(crate::eval_fresh(&source).expect("exp chain"), "true");
}

#[test]
fn long_binary_chains_evaluate_in_operand_order() {
    for count in [40usize, 5000] {
        let mid = count / 2;
        let mut terms = Vec::with_capacity(count);
        for i in 0..count {
            terms.push(match i {
                0 => "m('a')".to_owned(),
                _ if i == mid => "m('b')".to_owned(),
                _ if i == count - 1 => "m('c')".to_owned(),
                _ => "1".to_owned(),
            });
        }
        let source = format!(
            "let log=[]; function m(s){{log.push(s); return 1;}} let r={}; log.join('')+':'+r",
            terms.join("+")
        );
        assert_eq!(run_deep_source(source), format!("abc:{count}"));
        let mut throw_terms = Vec::with_capacity(count);
        for i in 0..count {
            throw_terms.push(match i {
                0 => "m('a')".to_owned(),
                _ if i == mid => "o.bad".to_owned(),
                _ if i == count - 1 => "m('z')".to_owned(),
                _ => "1".to_owned(),
            });
        }
        let source = format!(
            "let log=[]; let o={{get bad(){{log.push('get'); throw new Error('boom');}}}};\
             function m(s){{log.push(s); return 1;}} let out='';\
             try {{ {}; out='ok'; }} catch(e) {{ out=e.message; }} log.join(',')+':'+out",
            throw_terms.join("+")
        );
        assert_eq!(run_deep_source(source), "a,get:boom");
        let zeros = vec!["0"; count - 3].join("+");
        let source = format!(
            "let b=0; let calls=0; function a(){{calls++; return b+1;}} \
             let r={zeros}+a()+(b=2)+b; r+','+calls+','+b"
        );
        assert_eq!(run_deep_source(source), "5,1,2");
        let mut mixed = Vec::with_capacity(count);
        for i in 0..count {
            mixed.push(match i {
                0 => "1".to_owned(),
                _ if i == mid => "'x'".to_owned(),
                _ => "1".to_owned(),
            });
        }
        let source = format!("let r={}; r", mixed.join("+"));
        assert_eq!(
            run_deep_source(source),
            format!("{mid}x{}", "1".repeat(count - 1 - mid))
        );
    }
}

#[test]
fn long_logical_chains_short_circuit_and_keep_order() {
    for count in [40usize, 5000] {
        let mid = count / 2;
        let and_false = format!(
            "false{}",
            (0..count - 1)
                .map(|i| format!(" && m({i})"))
                .collect::<String>()
        );
        let source = format!(
            "let log=[]; function m(i){{log.push(i); return 0;}} let r={and_false}; \
             r+':'+log.length"
        );
        assert_eq!(run_deep_source(source), "false:0");
        let or_true = format!(
            "true{}",
            (0..count - 1)
                .map(|i| format!(" || m({i})"))
                .collect::<String>()
        );
        let source = format!(
            "let log=[]; function m(i){{log.push(i); return 0;}} let r={or_true}; \
             r+':'+log.length"
        );
        assert_eq!(run_deep_source(source), "true:0");
        let nullish = format!(
            "1{}",
            (0..count - 1)
                .map(|i| format!(" ?? m({i})"))
                .collect::<String>()
        );
        let source = format!(
            "let log=[]; function m(i){{log.push(i); return 0;}} let r={nullish}; \
             r+':'+log.length"
        );
        assert_eq!(run_deep_source(source), "1:0");
        let all_null = format!("{}7", "null ?? ".repeat(count - 1));
        assert_eq!(run_deep_source(all_null), "7");
        let and_chain = (0..count)
            .map(|i| format!("m({i})"))
            .collect::<Vec<_>>()
            .join(" && ");
        let source = format!(
            "let log=[]; function m(i){{log.push(i); return 1;}} let r={and_chain}; \
             r+':'+log.length+':'+log[0]+':'+log[log.length-1]"
        );
        assert_eq!(
            run_deep_source(source),
            format!("1:{count}:0:{}", count - 1)
        );
        for (op, stop_value, result) in [("&&", "0", "0"), ("||", "'v'", "v"), ("??", "99", "99")] {
            let chain = (0..count)
                .map(|i| format!("m({i})"))
                .collect::<Vec<_>>()
                .join(op);
            let filler = if op == "&&" { "1" } else { "null" };
            let source = format!(
                "let log=[]; function m(i){{log.push(i); return i==={mid}?{stop_value}:{filler};}} \
                 let r={chain}; r+':'+log.length+':'+log[0]+':'+log[log.length-1]"
            );
            assert_eq!(
                run_deep_source(source),
                format!("{result}:{}:0:{mid}", mid + 1)
            );
        }
    }
}

#[test]
fn long_member_chains_keep_order_and_errors() {
    for count in [40usize, 5000] {
        let chain = format!("o{}", ".a".repeat(count));
        let source = format!(
            "let log=[]; let count=0; \
             let o=new Proxy({{}},{{get(t,p){{count++; log.push(p); return o;}}}}); \
             let v={chain}; (v===o)+':'+count+':'+log.length+':'+log[0]+log[log.length-1]"
        );
        assert_eq!(run_deep_source(source), format!("true:{count}:{count}:aa"));
        let mid = count / 2;
        let source = format!(
            "let log=[]; let count=0; \
             let o=new Proxy({{}},{{get(t,p){{log.push(p); count++; \
             if(count==={mid}) throw new Error('boom'); return o;}}}}); let out; \
             try {{ {chain}; out='ok'; }} catch(e) {{ out=e.message; }} \
             out+':'+count+':'+log.length"
        );
        assert_eq!(run_deep_source(source), format!("boom:{mid}:{mid}"));
        let long_chain = format!("base{}", ".a".repeat(count));
        let source = format!(
            "let short; try {{ let z; z.a; }} catch(e) {{ short=e.name+':'+e.message; }} \
             let long; try {{ let base={{a:undefined}}; {long_chain}; }} \
             catch(e) {{ long=e.name+':'+e.message; }} (short===long)+'|'+short"
        );
        assert_eq!(
            run_deep_source(source),
            "true|TypeError:Cannot read properties of undefined (reading 'a')"
        );
    }
}

#[test]
fn short_chains_and_private_in_keep_their_paths() {
    let (chunks, _, id) = super::compile_source("a+b+c").expect("compile");
    let body = chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("root");
    let count = |op: Opcode| {
        body.code
            .iter()
            .filter(|&&word| crate::compiler::bytecode::decode_op(word) == op)
            .count()
    };
    assert_eq!(count(Opcode::Add), 2, "code={:?}", body.code);
    let (chunks, _, id) = super::compile_source("a.b.c").expect("compile");
    let body = chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("root");
    let gets = body
        .code
        .iter()
        .filter(|&&word| crate::compiler::bytecode::decode_op(word) == Opcode::GetPropIc)
        .count();
    assert_eq!(gets, 2, "code={:?}", body.code);
    let (chunks, _, id) = super::compile_source("a&&b").expect("compile");
    let body = chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("root");
    let jumps = body
        .code
        .iter()
        .filter(|&&word| crate::compiler::bytecode::decode_op(word) == Opcode::JmpIfFalse)
        .count();
    assert_eq!(jumps, 1, "code={:?}", body.code);
    assert_eq!(
        crate::eval_fresh(
            "class C { #x = 4; static has(o) { return #x in o; } } \
             C.has(new C()) + ':' + C.has({})"
        )
        .expect("private in"),
        "true:false"
    );
    let error = crate::eval_fresh("let a; a.a.a").expect_err("member error");
    assert_eq!(error.kind, ErrorKind::TypeError);
    assert_eq!(
        error.message,
        "Cannot read properties of undefined (reading 'a')"
    );
}

#[test]
fn deep_conditional_and_else_if_chains_compile_and_run() {
    for count in [560usize, 30_000] {
        let conditional = format!("{}7", "0?0:".repeat(count));
        assert_eq!(run_deep_source(conditional), "7");
        let mut else_if = String::from("let r=''; if(0)r='a';");
        for _ in 0..count {
            else_if.push_str("else if(0)r='b';");
        }
        else_if.push_str("else r='z'; r");
        assert_eq!(run_deep_source(else_if), "z");
    }
}

#[test]
fn conditional_associativity_and_dangling_else_are_unchanged() {
    assert_eq!(crate::eval_fresh("0?0:0?0:7").expect("chain"), "7");
    assert_eq!(
        crate::eval_fresh("true?1:false?2:3").expect("true arm"),
        "1"
    );
    assert_eq!(
        crate::eval_fresh("false?1:true?2:3").expect("right assoc"),
        "2"
    );
    assert_eq!(
        crate::eval_fresh("let x=0; if(true) if(false) x=1; else x=2; x").expect("dangling"),
        "2"
    );
    assert_eq!(
        crate::eval_fresh("let r=''; if(0)r='a'; else if(0)r='b'; else r='z'; r").expect("else if"),
        "z"
    );
    assert_eq!(
        crate::eval_fresh("lbl: { if (1) break lbl; } 4").expect("label"),
        "4"
    );
    assert_eq!(
        crate::eval_fresh("if (0) 'a'; else if (0) 'b'; else 'z'").expect("completion"),
        "z"
    );
}

#[test]
fn conditional_parse_errors_and_assignment_alternate_are_unchanged() {
    let error = crate::eval_fresh("a?b:c?").expect_err("incomplete conditional");
    assert_eq!(error.kind, ErrorKind::SyntaxError);
    assert_eq!(
        crate::eval_fresh("let a=false,b=1,c=0,d=5; let r=a?b:c=d; r+','+c")
            .expect("assign alternate"),
        "5,5"
    );
    let (chunks, _, id) = super::compile_source("a?b:c").expect("compile");
    let body = chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("root");
    let jumps = body
        .code
        .iter()
        .filter(|&&word| crate::compiler::bytecode::decode_op(word) == Opcode::JmpIfFalse)
        .count();
    assert_eq!(jumps, 1, "code={:?}", body.code);
}

#[test]
fn long_conditional_chains_keep_order_and_skip_dead_arms() {
    for count in [40usize, 5000] {
        let mid = count / 2;
        let mut chain = String::new();
        for i in 0..count {
            chain.push_str(&format!("t({i})?v({i}):"));
        }
        chain.push_str("42");
        let source = format!(
            "let log=[]; function t(i){{log.push('t'+i); return i==={mid};}} \
             function v(i){{log.push('v'+i); return i;}} let r={chain}; \
             r+':'+log.join(',')"
        );
        let mut expected_log: Vec<String> = (0..=mid).map(|i| format!("t{i}")).collect();
        expected_log.push(format!("v{mid}"));
        assert_eq!(
            run_deep_source(source),
            format!("{mid}:{}", expected_log.join(","))
        );
        let dead = format!(
            "let o={{get bad(){{throw new Error('bad');}}}}; \
             let r=1?7:{}o.bad; r",
            "o.bad?1:".repeat(count - 1)
        );
        assert_eq!(run_deep_source(dead), "7");
    }
}

fn label_prefix(count: usize) -> String {
    let mut labels = String::new();
    for i in 0..count {
        labels.push_str(&format!("l{i}:"));
    }
    labels
}

#[test]
fn deep_label_chains_compile_and_run() {
    let labels = format!("{};", label_prefix(70_000));
    compile_deep(labels).expect("70k labels compile");
    let labels = label_prefix(1000);
    compile_deep(format!("{labels};")).expect("1k labels compile");
    let source = format!("{} {{ let x=1; break l0; }} 7", label_prefix(10_000));
    assert_eq!(run_deep_source(source), "7");
}

#[test]
fn label_values_and_stacked_labels_are_unchanged() {
    assert_eq!(crate::eval_fresh("l0:{break l0} 7").expect("break"), "7");
    assert_eq!(
        crate::eval_fresh(
            "outer: for(let i=0;i<3;i++){ for(let j=0;j<3;j++){ \
             if(j===1) break outer; } } 7"
        )
        .expect("outer break"),
        "7"
    );
    assert_eq!(
        crate::eval_fresh(
            "let log=[]; outer: for(let i=0;i<3;i++){ \
             for(let j=0;j<3;j++){ if(j===1) continue outer; log.push(i+'-'+j); } } \
             log.join(',')"
        )
        .expect("continue"),
        "0-0,1-0,2-0"
    );
    assert_eq!(
        crate::eval_fresh("a:b:while(0){continue a} 7").expect("stacked labels"),
        "7"
    );
    assert_eq!(
        crate::eval_fresh("function f(){ l: while(0){} } l: while(0){} 7")
            .expect("function label scope"),
        "7"
    );
}

#[test]
fn label_errors_are_unchanged() {
    let error = crate::eval_fresh("a:a:;").expect_err("duplicate");
    assert_eq!(error.kind, ErrorKind::SyntaxError);
    assert_eq!(error.message, "Label 'a' has already been declared");
    let error = crate::eval_fresh("lbl: { continue lbl; }").expect_err("continue non-loop");
    assert_eq!(error.kind, ErrorKind::SyntaxError);
    assert_eq!(
        error.message,
        "Continue label must denote an iteration statement"
    );
}

#[test]
fn deep_source_shapes_return_errors_without_overflow() {
    let shapes = [
        format!("{}1{}", "(".repeat(5000), ")".repeat(5000)),
        format!("{}1{}", "[".repeat(5000), "]".repeat(5000)),
        format!("{}1{}", "({a:".repeat(5000), "})".repeat(5000)),
        format!("{}1{}", "{".repeat(5000), "}".repeat(5000)),
        format!(
            "{}1{}",
            "(function(){return ".repeat(5000),
            "})()".repeat(5000)
        ),
        format!("{}1{}", "if(0){".repeat(5000), "}".repeat(5000)),
        format!("{}1{}", "for(;;){".repeat(5000), "}".repeat(5000)),
        format!("let {}x{}=[];", "[".repeat(5000), "]".repeat(5000)),
        format!("{}1{}", "f(".repeat(5000), ")".repeat(5000)),
    ];
    for source in shapes {
        let error =
            compile_on_stack(NESTING_TEST_STACK, source).expect_err("deep shape should fail");
        assert!(
            error.contains("Maximum parser nesting depth exceeded")
                || error.contains("Maximum chain length exceeded"),
            "unexpected error: {error}"
        );
    }
}

/// The use of a rest parameter decides whether the function creates an array for it. The scan for
/// that reads the whole function, so it has to survive the same code as the rest of the compiler.
#[test]
fn deep_code_around_a_rest_parameter_compiles_and_runs() {
    let run = |code: String| {
        let source = format!("(function (x, ...a) {{ {code} }})(0, 1, 2)");
        run_on_stack(NESTING_TEST_STACK, move || {
            super::run_with(&source, false).expect("deep script result")
        })
    };
    for count in [560usize, 10_000, 30_000] {
        let conditional = format!("return {}a.length", "x?0:".repeat(count));
        assert_eq!(run(conditional), "2", "conditional {count}");
        let arms = "else if(x)return 'b';".repeat(count);
        let else_if = format!("if(x)return 'a';{arms}else return a.length");
        assert_eq!(run(else_if), "2", "else if {count}");
    }
    let logical = format!("return {}a.length", "x||".repeat(10_000));
    assert_eq!(run(logical), "2");
    let members = format!(
        "(function (x, ...a) {{ return [x{}, a.length] }})",
        ".a".repeat(70_000)
    );
    compile_on_stack(NESTING_TEST_STACK, members).expect("a scan that gives up is no error");
}

#[test]
fn deep_source_working_depths_compile_and_run() {
    let shapes: [(&str, String, &str); 14] = [
        (
            "parens",
            format!("{}1{}", "(".repeat(509), ")".repeat(509)),
            "1",
        ),
        (
            "arrays",
            format!("{}1{}.length", "[".repeat(252), "]".repeat(252)),
            "1",
        ),
        (
            "objects",
            format!(
                "{}1{}.a.a !== undefined",
                "({a:".repeat(251),
                "})".repeat(251)
            ),
            "true",
        ),
        (
            "blocks",
            format!("{}1{}", "{".repeat(659), "}".repeat(659)),
            "1",
        ),
        (
            "functions",
            format!(
                "{}1{}",
                "(function(){return ".repeat(158),
                "})()".repeat(158)
            ),
            "1",
        ),
        (
            "arrows",
            format!("{}1{}", "(()=>".repeat(221), ")()".repeat(221)),
            "1",
        ),
        (
            "classes",
            format!(
                "typeof ({}Object{})",
                "(class extends ".repeat(250),
                " {})".repeat(250)
            ),
            "function",
        ),
        ("unary", format!("{}1", "!".repeat(1024)), "true"),
        (
            "new",
            format!(
                "function C(){{return C;}} typeof ({}C())",
                "new ".repeat(253)
            ),
            "function",
        ),
        (
            "templates",
            format!("{}1{}", "`${".repeat(107), "}`".repeat(107)),
            "1",
        ),
        (
            "ifs",
            format!("{}1;{}", "if (1) {".repeat(406), "}".repeat(406)),
            "1",
        ),
        (
            "loops",
            format!("{}1;{}", "for (;;) {".repeat(356), "break;}".repeat(356)),
            "1",
        ),
        (
            "destr",
            format!(
                "function g({}x{}) {{ return x; }} g({}7{})",
                "[".repeat(9),
                "]".repeat(9),
                "[".repeat(9),
                "]".repeat(9)
            ),
            "7",
        ),
        (
            "calls",
            format!(
                "function f(x){{return x;}} {}1{}",
                "f(".repeat(126),
                ")".repeat(126)
            ),
            "1",
        ),
    ];
    for (name, source, expected) in shapes {
        let result = run_on_stack(NESTING_TEST_STACK, move || {
            super::run_with(&source, false).expect("deep script result")
        });
        assert_eq!(result, expected, "{name}");
    }
}

#[test]
fn impossible_24_bit_jump_reports_the_existing_error() {
    with_test_ctx(|compiler| {
        let f = compiler.ctx_mut();
        f.code = vec![0];
        f.spans = crate::compiler::bytecode::SpanWriter::from_slice(&[Span::default()]);
        f.labels.push(Some((1 << 23) + 1));
        f.fixups.push(Fixup {
            pc: 0,
            label: 0,
            kind: FixupKind::Rel24,
        });
        let error = resolve_jumps(f).unwrap_err().into_inner();
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, "jump delta out of 24-bit range");
    });
}

#[test]
fn a_full_name_table_keeps_room_for_global_names_and_then_fails() {
    with_test_ctx(|compiler| {
        let mut taken = 0;
        while compiler.property_atom_idx(Atom(taken)).is_some() {
            taken += 1;
        }
        assert_eq!(taken, 0xC000);
        assert_eq!(compiler.property_atom_idx(Atom(9)), Some(9));
        let limit = u32::from(u16::MAX);
        for raw in taken..limit {
            assert!(compiler.chunk_atom_idx(Atom(raw)).is_ok(), "{raw}");
        }
        assert_eq!(compiler.property_atom_idx(Atom(taken)), Some(0xC000));
        assert_eq!(compiler.property_atom_idx(Atom(limit)), None);
        let error = compiler
            .chunk_atom_idx(Atom(limit))
            .unwrap_err()
            .into_inner();
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, "chunk atom table overflow");
    });
}

#[test]
fn a_function_after_a_large_one_starts_with_empty_tables() {
    let writes: String = (0..40)
        .map(|index| format!("o.p{index} = 'text {index}'; o[{index}.5] = {index};"))
        .collect();
    let source = format!(
        "function large(o) {{
            next: for (let i = 0; i < 3; i++) {{
                const read = () => i;
                try {{ {writes} if (i) continue next; }} catch (e) {{ return read() + e }}
            }}
            return o;
        }}
        function small(o) {{ return o.p39 + o.other + [1.25, 'text'].length }}
        small(large({{ other: '!' }}))"
    );
    assert_eq!(run_deep_source(source), "text 39!2");
}
