// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Small windows into Wind's private state for Gale's compiler.

use crate::compiler::bytecode::ChunkBody;
use crate::value::StringId;
use crate::vm::Vm;

/// Text of a string constant, with lone surrogates replaced.
pub fn string_text(vm: &Vm, id: StringId) -> String {
    vm.heap.strings.to_rust_string_lossy(id)
}

/// Identifies a function's bytecode, with its constants and names.
pub fn key_hash(vm: &Vm, body: &ChunkBody) -> u64 {
    super::key_hash(body, &vm.atoms, &vm.heap.strings)
}
