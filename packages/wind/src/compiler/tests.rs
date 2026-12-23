// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compiler, verifier, and swap tests.

mod applied_arguments;
mod arguments_map;
mod arrow_arguments;
mod assignment_aliasing;
mod boa_cases;
mod builtin_iteration;
mod call_order;
mod branches;
mod class_elements;
mod class_fields;
mod class_scope;
mod completion;
mod const_pool;
mod declared_arguments;
mod derived_this;
mod dynamic_scope;
mod early_reads;
mod eval_scope;
mod eval_slots;
mod extra_arguments;
mod features;
mod function_names;
mod global_tdz;
mod hoisting;
mod init_order;
mod large_calls;
mod limits;
mod loop_lexical;
mod new_class_expr;
mod nesting_chains;
mod new_target;
mod numeric_code;
mod ordinary_code;
mod optional_calls;
mod private_names;
mod register_reuse;
mod spill;
mod super_home;
mod swap_restore;
mod switch_tables;
mod tagged_template;
mod typeof_parens;
mod undefined_vars;
mod unwritten_registers;
mod updates;
mod verifier_edges;
mod wide_local_calls;

use super::*;
use crate::DefaultHost;
use crate::atom::AtomTable;
use crate::heap::Heap;
use crate::parser::{parse_module, parse_script};
use crate::realm::Realm;
use crate::value::Value;

fn run_with(source: &str, single: bool) -> Option<String> {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let id = if single {
        match crate::compiler::single_pass::try_compile_script_single_pass(
            source,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
        ) {
            None => return None,
            Some(Ok(id)) => id,
            Some(Err(error)) => panic!("{source}: {error}"),
        }
    } else {
        let program = parse_script(source, &mut vm.atoms, false)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        crate::compiler::compile_script(
            &program,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            false,
        )
        .unwrap_or_else(|error| panic!("{source}: {error}"))
    };
    for index in 1..=vm.chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        if let Some(body) = vm
            .chunks
            .get(crate::value::ChunkId::new(raw))
            .and_then(|chunk| chunk.as_resident())
        {
            verify_chunk(body).unwrap_or_else(|error| panic!("{source}: {error}"));
        }
    }
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let mut host = DefaultHost;
    let value = vm
        .execute_chunk(id, this, &[], &mut host)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let text = crate::vm::ops::to_string_value_with_host(vm, &mut host, value)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let Some(id) = text.as_string() else {
        panic!("{source}: result is not a string");
    };
    Some(vm.heap.strings.to_rust_string_lossy(id))
}

/// Runs the script through the AST compiler and, when it accepts the script, the single-pass
/// compiler, and checks both return the same string.
fn eval_both(source: &str) -> String {
    let ast = run_with(source, false).expect("ast result");
    if let Some(single) = run_with(source, true) {
        assert_eq!(single, ast, "single-pass vs AST mismatch for {source}");
    }
    ast
}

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
