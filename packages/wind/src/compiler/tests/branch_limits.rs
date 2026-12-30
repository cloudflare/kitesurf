// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deep-input compiler tests for analysis walkers, upvalue closes, and jump expansion.

use std::thread;
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::ToString;

use crate::atom::Atom;
use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, Opcode};
use crate::compiler::emit::{Compiler, Fixup, FixupKind};
use crate::compiler::resolve_jumps;
use crate::error::Span;
use crate::heap::Heap;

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
fn annex_b_and_scope_walks_keep_sloppy_hoisting_semantics() {
    let cases = [
        ("(function(){ { { var x = 7; } } return x; })()", "7"),
        (
            "(function(){ { function g(){return 4;} } return g(); })()",
            "4",
        ),
        (
            "(function(){ if (1) function q(){return 5;} return q(); })()",
            "5",
        ),
        (
            "(function(){ try { throw {a:1}; } catch ({a}) { var x = a; } return x; })()",
            "1",
        ),
        (
            "(function(){ for (let i=0;i<2;i++) { var z=i; } return z; })()",
            "1",
        ),
        (
            "(function(){ switch(1){ case 0: var s=0; break; case 1: var s=9; break; } return s; })()",
            "9",
        ),
        (
            "(function(){ var out=0; for (const k of [1,2,3]) { out += k; } return out; })()",
            "6",
        ),
        (
            "(function(){ var i=0; while(i<3){ i++; } do { i++; } while(i<4); return i; })()",
            "4",
        ),
        ("(function(){ with({a:3}) { return a; } })()", "3"),
        ("'use strict'; { var x=6; } x", "6"),
    ];
    for (source, expected) in cases {
        assert_eq!(
            crate::eval_fresh(source).expect(source),
            expected,
            "{source}"
        );
    }
}

#[test]
fn deeply_nested_blocks_and_patterns_keep_their_bindings() {
    let blocks = format!(
        "(function(){{ {}var x=1; {} return x; }})()",
        "{".repeat(500),
        "}".repeat(500)
    );
    let result = run_on_stack(DEEP_STACK, move || {
        super::run_with(&blocks, false).expect("deep blocks")
    });
    assert_eq!(result, "1");
    let depth = 9usize;
    let pattern = format!(
        "(function f({open}x{close}){{ return x; }})({open}9{close})",
        open = "[".repeat(depth),
        close = "]".repeat(depth)
    );
    let result = run_on_stack(NESTING_TEST_STACK, move || {
        super::run_with(&pattern, false).expect("deep pattern")
    });
    assert_eq!(result, "9");
    let depth = 120usize;
    let deep = format!(
        "(function f({open}x{close}){{ return x; }})({open}9{close})",
        open = "[".repeat(depth),
        close = "]".repeat(depth)
    );
    let (kind, message) = run_on_stack(NESTING_TEST_STACK, move || {
        match super::compile_source(&deep) {
            Ok(_) => panic!("deep pattern compiled"),
            Err(error) => (error.kind, error.message.as_str().to_owned()),
        }
    });
    assert_eq!(kind, crate::error::ErrorKind::SyntaxError);
    assert_eq!(message, "register pressure exceeds 255 registers");
}

#[test]
fn close_upvalues_sentinel_handles_full_fast_register_file() {
    let span = Span::default();
    with_test_ctx(|compiler| {
        compiler.ctx_mut().locals_next = crate::compiler::emit::MAX_LOCAL_REG;
        compiler.ctx_mut().max_regs = crate::compiler::emit::MAX_LOCAL_REG;
        compiler.ctx_mut().wide_locals_next = crate::compiler::bytecode::WIDE_SLOT_BASE;
        compiler.close_upvalues_from(
            crate::compiler::emit::MAX_LOCAL_REG,
            crate::compiler::bytecode::WIDE_SLOT_BASE,
            span,
        );
        assert!(compiler.ctx().code.is_empty());
        compiler.ctx_mut().wide_locals_next = 300;
        compiler.close_upvalues_from(
            crate::compiler::emit::MAX_LOCAL_REG,
            crate::compiler::bytecode::WIDE_SLOT_BASE,
            span,
        );
        let code = &compiler.ctx().code;
        assert_eq!(code.len(), 2);
        assert_eq!(crate::compiler::bytecode::decode_op(code[0]), Opcode::Ext);
        assert_eq!(
            crate::compiler::bytecode::decode_a(code[0]),
            crate::compiler::bytecode::ExtOp::CloseUpvals as u8
        );
        assert_eq!(
            crate::compiler::bytecode::decode_bx(code[0]),
            u16::from(crate::compiler::bytecode::NO_FAST_REG)
        );
        assert_eq!(
            code[1],
            u32::from(crate::compiler::bytecode::WIDE_SLOT_BASE)
        );
        compiler.ctx_mut().code.clear();
        compiler.close_upvalues_from(254, 300, span);
        let code = &compiler.ctx().code;
        assert_eq!(crate::compiler::bytecode::decode_bx(code[0]), 254);
    });
}

#[test]
fn fused_jump_expands_after_a_rel16_expansion_grows_its_span() {
    let span_of =
        |len: usize| crate::compiler::bytecode::SpanWriter::from_slice(&vec![Span::default(); len]);
    with_test_ctx(|compiler| {
        let len = 40_002usize;
        let f = compiler.ctx_mut();
        f.code = vec![0; len];
        f.spans = span_of(len);
        f.labels.push(Some(128));
        f.labels.push(Some(len - 2));
        f.fixups.push(Fixup {
            pc: 0,
            label: 0,
            kind: FixupKind::Fused {
                op: Opcode::LtJmpFalse,
                a: 0,
                b: 1,
            },
        });
        f.fixups.push(Fixup {
            pc: 10,
            label: 1,
            kind: FixupKind::Rel16 {
                op: Opcode::JmpIfFalse,
                a: 0,
            },
        });
        resolve_jumps(f)
            .map_err(|e| e.into_inner().to_string())
            .expect("joint expansion resolves");
        assert_eq!(f.code.len(), len + 2);
        assert_eq!(
            crate::compiler::bytecode::decode_op(f.code[0]),
            Opcode::CmpJmp
        );
    });
    with_test_ctx(|compiler| {
        let len = 40_002usize;
        let f = compiler.ctx_mut();
        f.code = vec![0; len];
        f.spans = span_of(len);
        f.labels.push(Some(126));
        f.labels.push(Some(len - 2));
        f.fixups.push(Fixup {
            pc: 0,
            label: 0,
            kind: FixupKind::Fused {
                op: Opcode::LtJmpFalse,
                a: 0,
                b: 1,
            },
        });
        f.fixups.push(Fixup {
            pc: 10,
            label: 1,
            kind: FixupKind::Rel16 {
                op: Opcode::JmpIfFalse,
                a: 0,
            },
        });
        resolve_jumps(f)
            .map_err(|e| e.into_inner().to_string())
            .expect("in-range fused jump stays fused");
        assert_eq!(f.code.len(), len + 1);
        assert_eq!(
            crate::compiler::bytecode::decode_op(f.code[0]),
            Opcode::LtJmpFalse
        );
    });
}
