// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred function compilation: per-VM lazy entries, stub chunks, and compilation.



use crate::atom::Atom;
use crate::compiler::emit::Compiler;
};
use crate::error::{ErrorKind, JsError, Span};
use crate::heap::Heap;
use crate::parser::PError;
use crate::parser::ast::{FunctionKind, LazyBits};
use crate::value::ChunkId;

fn internal(message: &'static str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

fn shifted_bounds(span: Span, origin: i64) -> Option<(u32, u32)> {
    let start = i64::from(span.start) + origin;
    let end = i64::from(span.end) + origin;
    if start < 0 || end < start || end > i64::from(u32::MAX) {
        return None;
    }
    Some((start as u32, end as u32))
}

pub(crate) fn shift_error(mut error: JsError, delta: i64) -> JsError {
    if delta != 0
        && let Some(span) = error.span
    {
        let start = (i64::from(span.start) + delta).clamp(0, i64::from(u32::MAX)) as u32;
        let end = (i64::from(span.end) + delta).clamp(0, i64::from(u32::MAX)) as u32;
        error.span = Some(Span::new(start, end));
    }
    error
}

/// Takes the VM's store, runs `run`, and restores the store on every path.
pub(crate) fn with_vm_store<R>(
    vm: &mut crate::vm::Vm,
) -> R {
    let result = run(vm, &mut store);
    vm.lazy_store = store;
    result
}

pub(crate) fn compile_script_source(
    vm: &mut crate::vm::Vm,
    source: &str,
) -> Result<ChunkId, JsError> {
    let preparse_min_bytes = if vm.lazy_policy.force {
        1
    } else {
        vm.lazy_policy.min_bytes
    };
        preparse_min_bytes,
    let (arena, mut lazy_refs) = vm.chunks.take_parser_scratch(source.len());
    let program = crate::parser::parse_script_rules_with_scratch(
        source,
        &mut vm.atoms,
        false,
        rules,
        arena,
        &mut lazy_refs,
    );
    vm.chunks.return_lazy_refs(lazy_refs);
    let program = program?;
    with_vm_store(vm, |vm, store| {
        store.proposals = vm.proposals;
            &program,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            false,
            store,
            script,
        );
        vm.chunks.return_ast_arena(program.arena);
        if result.is_ok() {
        } else {
            // Stubs that stay behind would later free entries that belong to other functions.
            // Those take over the numbers of the entries that go away here.
            vm.chunks.truncate(first);
        }
        store.drop_empty_script(script);
        result
    })
    store.proposals = vm.proposals;
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
        &mut store,
        script,
    );
    vm.chunks.return_ast_arena(program.arena);
    if result.is_ok() {
    }
    if result.is_err() {
    }
    store.drop_empty_script(script);
    vm.lazy_store = store;
    result
}

/// Compiles one deferred function's source slice and returns the new root chunk id.
#[optimize(size)]
pub(crate) fn compile_lazy_entry(
    source_all: &str,
    heap: &mut Heap,
    atoms: &mut crate::atom::AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, JsError> {
    let _nesting = crate::nesting::start();
    store.begin();
    let source = source_all
        .get(start..end)
        .ok_or_else(|| internal("lazy function span out of bounds"))?;
    let rules = crate::parser::EvalRules {
        decode_surrogates: false,
    };
    let arena = chunks.take_ast_arena(source.len());
        FunctionKind::Method => {
            let params_off = method_params_offset(source)
                .filter(|&offset| offset > 0)
                .ok_or_else(|| internal("lazy method header has no parameter list"))?;
            let parsed = crate::parser::preparse::parse_lazy_entry_rules_with_scratch(
                &wrapped, atoms, strict, rules, arena,
            )
            .map_err(|error| shift_error(error, delta))?;
        }
        _ => {
                FunctionKind::Expression => 1,
                FunctionKind::Method => unreachable!(),
            };
            let parsed = if origin_offset == 0 {
                crate::parser::preparse::parse_lazy_entry_rules_with_scratch(
                    source, atoms, strict, rules, arena,
                )
            } else {
                crate::parser::preparse::parse_lazy_entry_rules_with_scratch(
                    arena,
            }
            .map_err(|error| shift_error(error, delta))?;
            (parsed, delta)
        }
    };
    let fn_id = find_function_id(&parsed)
        .ok_or_else(|| internal("lazy source did not contain a function"))?;
    let policy = store.policy;
    let result = crate::compiler::spill::compile_or_spill(
        heap,
        atoms,
        chunks,
        |heap, atoms, chunks, spill| {
            let mut compiler = Compiler::new(
                &parsed.arena,
                &parsed.arena.strings,
                heap,
                atoms,
                chunks,
                spill,
            );
            compiler.lazy_origin = delta;
            compiler.lazy_policy = policy;
                Some(snapshot) => {
                    compiler.funcs.len().saturating_sub(1)
                }
                None => {
                    0
                }
            };
            *store = compiler.lazy_store.take().unwrap_or_default();
            result
        },
    );
    chunks.return_ast_arena(parsed.arena);
    if let Some(body) = chunks
        .get_mut(chunk_id)
    {
    }
    shift_chunk_spans(chunks, first_id, delta).map_err(PError::into_inner)?;
    }
    Ok(chunk_id)
}

#[optimize(size)]
pub(crate) fn compile_lazy_at(
    vm: &mut crate::vm::Vm,
    lazy_id: u32,
    chunk_id: ChunkId,
) -> Result<(), JsError> {
    with_vm_store(vm, |vm, store| {
            return Err(internal("invalid lazy function id"));
        };
            return Err(internal("missing lazy script source"));
        };
        let outcome = compile_lazy_entry(
            store,
            &source,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
        )
        .and_then(|root| {
            if vm.chunks.replace_lazy_chunk(chunk_id, root) {
                Ok(())
            } else {
                Err(internal("lazy chunk replacement failed"))
            }
        });
        if let Err(error) = outcome {
            // A page can call a function that does not compile again and again.
            vm.chunks.truncate(first_new);
            return Err(error);
        }
        vm.lazy_compiled = vm.lazy_compiled.wrapping_add(1);
        Ok(())
    })
}

/// Compiles every still-deferred function without running it; test and measurement helper.
pub fn compile_all_lazy(vm: &mut crate::vm::Vm) -> Result<(usize, u64), JsError> {
    with_vm_store(vm, |vm, store| {
        let mut compiled = 0usize;
        let mut slice_bytes = 0u64;
        let mut cursor = 0usize;
        {
            cursor = lazy_id as usize + 1;
                return Err(internal("missing lazy script source"));
            };
            compile_lazy_entry(
                store,
                &source,
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
            )?;
            compiled += 1;
        }
        Ok((compiled, slice_bytes))
    })
}

fn slice_len(entry: &LazyEntry) -> u64 {
}

fn lazy_span_flags(func: &crate::parser::ast::FunctionAst, strict: bool) -> u16 {
    (if strict { FLAG_STRICT } else { 0 })
        | (if func.is_arrow { FLAG_ARROW } else { 0 })
        | (if func.is_generator { FLAG_GENERATOR } else { 0 })
        | (if func.is_async { FLAG_ASYNC } else { 0 })
}

impl<'a> Compiler<'a> {
        let Some(store) = self.lazy_store.as_ref() else {
            return false;
        };
        let func = &self.arena.functions[fn_id.0 as usize];
        let bits = func.lazy;
        if !bits.has(LazyBits::ALLOWED)
            || bits.has(LazyBits::DYNAMIC)
        {
            return false;
        }
        let policy = self.lazy_policy;
            return false;
        }
        let Some((full_start, full_end)) = shifted_bounds(func.span, self.lazy_origin) else {
            return false;
        };
        let Some(script) = store
            .scripts
            .get(self.lazy_script as usize)
            .and_then(|slot| slot.as_ref())
        else {
            return false;
        };
            return false;
        }
            let Some(slice) = script.source.get(full_start as usize..full_end as usize) else {
                return false;
            };
            if !method_params_offset(slice).is_some_and(|offset| offset > 0) {
                return false;
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn apply_pending_lazy_plan(&mut self) {
        let Some(plan) = self.pending_lazy_plan.take() else {
            return;
        };
        let index = self.cur;
        self.funcs[index].upvalues = plan.descs.clone();
        self.funcs[index].upvalue_cache =
            crate::compiler::scope::UpvalueCache::from_pairs(plan.pairs.clone());
        self.lazy_plan = Some(Box::new((index, *plan)));
    }

    #[inline(always)]
    pub(crate) fn compile_child_function(
        &mut self,
        fn_id: crate::parser::ast::FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, PError> {
            self.compile_lazy_child_function(fn_id, parent, extra_flags)
        } else {
            self.compile_function_chunk(fn_id, parent, extra_flags)
        };
        if result.is_err() {
        }
        result
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn compile_lazy_child_function(
        &mut self,
        fn_id: crate::parser::ast::FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, PError> {
    }

    #[optimize(size)]
    pub(crate) fn make_lazy_stub(
        &mut self,
        fn_id: crate::parser::ast::FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, PError> {
        let func = &self.arena.functions[fn_id.0 as usize];
        let span = func.span;
        let name = func.name.unwrap_or(Atom::INVALID);
        let is_arrow = func.is_arrow;
        let strict = func.strict || self.funcs[parent].strict;
        let bits = func.lazy;
        let params = func.params;
        let func_kind = func.kind;
        let parse_flags = lazy_span_flags(func, strict);
        let (full_start, full_end) = shifted_bounds(span, self.lazy_origin)
            .ok_or_else(|| internal("lazy span out of range"))?;
        if params.len as usize > crate::compiler::bytecode::MAX_PARAM_COUNT {
            return Err(internal("too many function parameters").into());
        }
        let length = u16::try_from(self.function_length(params))
            .map_err(|_| internal("too many function parameters"))?;
        let mut binding_ids: SmallVec<[u32; 8]> = SmallVec::new();
        let mut descs: Vec<UpvalueDesc> = Vec::new();
                }
                }
            }
        drop(refs);
        let privates: SmallVec<[Atom; 8]> =
        let Some(store) = self.lazy_store.as_mut() else {
            return Err(internal("missing lazy store").into());
        };
        let priv_idx = store.push_privates(&privates).map_err(PError::from)?;
            source_start: full_start,
            source_end: full_end,
            name,
            length,
        };
    }
}

#[cfg(test)]
#[path = "lazy_store_tests.rs"]
mod tests;
