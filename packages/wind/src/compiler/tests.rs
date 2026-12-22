// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compiler, verifier, and swap tests.

mod arguments_map;
mod arrow_arguments;
mod assignment_aliasing;
mod boa_cases;
mod completion;
mod dynamic_scope;
mod eval_scope;
mod eval_slots;
mod features;
mod function_names;
mod new_target;
mod private_names;
mod register_reuse;
mod super_home;
mod updates;
mod wide_local_calls;

use super::*;
use crate::atom::AtomTable;
use crate::heap::Heap;
use crate::parser::{parse_module, parse_script};

fn compile_source(source: &str) -> Result<(ChunkArena, AtomTable, ChunkId), crate::error::JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_script(source, &mut atoms, false)?;
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let id = compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)?;
    Ok((chunks, atoms, id))
}

fn compile_module_source(source: &str) -> Result<(ChunkArena, ChunkId), crate::error::JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_module(source, &mut atoms)?;
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let id = compile_module(&program, &mut heap, &mut atoms, &mut chunks)?;
    Ok((chunks, id))
}

#[test]
fn compiles_and_verifies_basic_script() {
    let (chunks, _, id) = compile_source("let x = 1 + 2; x").expect("compile");
    let body = chunks
        .get(id)
        .and_then(|c| c.as_resident())
        .expect("resident");
    verify_chunk(body).expect("verify");
}
