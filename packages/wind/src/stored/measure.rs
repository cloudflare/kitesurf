// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Does what first calls do without running the page, to compare loading with compiling.

use crate::compiler::bytecode::{Opcode, decode_a, decode_op};
use crate::compiler::lazy_store::compile_lazy_at;
use crate::error::{JsError, Span};
use crate::module::runtime::{ModuleRuntime, ModuleSourceLoader};
use crate::value::ChunkId;
use crate::vm::Vm;

/// The deferred function of `chunk` and the source span that the compiler will use for it.
fn deferred(vm: &Vm, chunk: ChunkId) -> Option<(u32, Span)> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    let word = *body.code.first()?;
    if decode_op(word) != Opcode::CompileLazy || decode_a(word) != 0 {
        return None;
    }
    let id = body.code[1];
    let entry = vm.lazy_store.entries.get(id as usize)?.as_deref()?;
    Some((
        id,
        Span::new(entry.span.source_start, entry.span.source_end),
    ))
}

/// Loads or compiles the functions from chunk `first` on that `wanted` accepts, and the wanted
/// ones inside them. Returns how many there were.
pub fn call_functions(
    vm: &mut Vm,
    first: usize,
    wanted: &dyn Fn(Span) -> bool,
) -> Result<u32, JsError> {
    let mut count = 0;
    let mut index = first as u32;
    while (index as usize) < vm.chunks.len() {
        index += 1;
        let Some(chunk) = core::num::NonZeroU32::new(index).map(ChunkId::new) else {
            continue;
        };
        if super::is_stub(vm, chunk) {
            let body = vm.chunks.get(chunk).and_then(|entry| entry.as_resident());
            if body.is_some_and(|body| wanted(body.source_span)) {
                super::load_function(vm, chunk)?;
                count += 1;
            }
        } else if let Some((id, span)) = deferred(vm, chunk)
            && wanted(span)
        {
            compile_lazy_at(vm, id, chunk)?;
            count += 1;
        }
    }
    Ok(count)
}

/// Loads and links the graph of the module at `url`, with the code of all modules but not their
/// functions.
pub fn link_modules(
    vm: &mut Vm,
    runtime: &mut ModuleRuntime,
    loader: &mut dyn ModuleSourceLoader,
    url: &str,
) -> Result<(), JsError> {
    let first = vm.chunks.len() as u32;
    runtime.link_import(vm, None, loader, url, None)?;
    for index in first + 1..=vm.chunks.len() as u32 {
        let id = ChunkId::new(core::num::NonZeroU32::new(index).expect("chunks count from one"));
        if super::load::place_of(vm, id).is_some_and(|(_, function)| function < 2) {
            super::load_function(vm, id)?;
        }
    }
    Ok(())
}
