// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{IrBinOp, IrBlock, IrFunction, IrOp, IrSink, emit_ir};
use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, ChunkBody};
use crate::compiler::compile_script;
use crate::heap::Heap;
use crate::parser::parse_script;
use crate::value::ChunkId;

fn function(source: &str, name: &str) -> ChunkBody {
    let mut atoms = AtomTable::with_known_names();
    let program = parse_script(source, &mut atoms, false).expect("parse");
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    compile_script(&program, &mut heap, &mut atoms, &mut chunks, false).expect("compile");
    for raw in 1..=chunks.len() as u32 {
        let Some(id) = core::num::NonZeroU32::new(raw).map(ChunkId::new) else {
            continue;
        };
        let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) else {
            continue;
        };
        if atoms.resolve(body.name) == Some(name) {
            return body.clone();
        }
    }
    panic!("function {name} not found");
}

#[derive(Default)]
struct Recorder {
    blocks: Vec<IrBlock>,
    pcs: Vec<u32>,
    ops: Vec<IrOp>,
}

impl IrSink for Recorder {
    fn on_block(&mut self, block: IrBlock) {
        self.blocks.push(block);
    }

    fn on_op(&mut self, pc: u32, op: IrOp) {
        self.pcs.push(pc);
        self.ops.push(op);
    }
}

fn assert_parity(body: &ChunkBody) -> IrFunction {
    let function = IrFunction::from_chunk(body);
    let mut recorder = Recorder::default();
    emit_ir(body, &mut recorder);
    assert_eq!(function.blocks, recorder.blocks);
    assert_eq!(function.pcs, recorder.pcs);
    assert_eq!(function.ops, recorder.ops);
    assert_eq!(function.blocks.first().map(|block| block.start_pc), Some(0));
    assert!(
        function
            .blocks
            .iter()
            .enumerate()
            .all(|(index, block)| block.id == index as u32)
    );
    assert!(
        function
            .blocks
            .windows(2)
            .all(|pair| pair[0].start_pc < pair[1].start_pc)
    );
    function
}

#[test]
fn loop_has_header_branch_and_arithmetic() {
    let source = "function loop(flag, n) { let s = 0; let i = 0; \
        while (flag) { s = s + i; i = i + 1; if (i > n) flag = false; } return s; }";
    let body = function(source, "loop");
    let function = assert_parity(&body);
    let headers: Vec<u32> = function
        .blocks
        .iter()
        .filter(|block| block.is_loop_header)
        .map(|block| block.start_pc)
        .collect();
    assert!(!headers.is_empty(), "loop headers: {headers:?}");
    assert!(
        function.ops.iter().any(|op| matches!(
            op,
            IrOp::BinOp {
                op: IrBinOp::Add,
                ..
            }
        )),
        "expected a typed Add op"
    );
    assert!(
        function
            .ops
            .iter()
            .any(|op| matches!(op, IrOp::Branch { .. })),
        "expected a typed Branch op"
    );
    assert!(
        function
            .ops
            .iter()
            .any(|op| matches!(op, IrOp::Return { .. })),
        "expected a Return op"
    );
}

#[test]
fn property_access_lowers_to_inline_cache_ops() {
    let body = function(
        "function props(o, v) { let x = o.a; o.b = v; return x; }",
        "props",
    );
    let function = assert_parity(&body);
    assert!(
        function
            .ops
            .iter()
            .any(|op| matches!(op, IrOp::GetPropIc { .. })),
        "expected GetPropIc"
    );
    assert!(
        function
            .ops
            .iter()
            .any(|op| matches!(op, IrOp::SetPropIc { .. })),
        "expected SetPropIc"
    );
}

#[test]
fn call_lowers_to_call_op() {
    let body = function("function caller(f, x) { return f(x); }", "caller");
    let function = assert_parity(&body);
    assert!(
        function
            .ops
            .iter()
            .any(|op| matches!(op, IrOp::Call { argc: 1, .. })),
        "expected Call with argc 1"
    );
}
