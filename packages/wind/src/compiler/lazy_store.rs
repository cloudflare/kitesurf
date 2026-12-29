// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred function compilation: per-VM lazy entries, stub chunks, and compilation.

use alloc::sync::Arc;
use alloc::format;
use alloc::boxed::Box;
use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkArena, ChunkFlags, SourceText, UpvalueDesc, source_text_from_str};
use crate::compiler::emit::Compiler;
use crate::compiler::lazy::{
    LazyCompilerSnapshot, find_function_id, method_params_offset, shift_chunk_spans, wrapper_offset,
};
use crate::compiler::lazy_table::{
    CTX_ALLOW_NEW_TARGET, CTX_ALLOW_SUPER, CTX_ALLOW_SUPER_CALL, CTX_AWAIT_RESERVED,
    CTX_CLASS_INIT, CTX_IS_MODULE, CTX_PATCH_FIELDS, CTX_PROPOSALS, CTX_YIELD_RESERVED,
    LazySnapshotSlot, NewLazyEntry, OVERFLOW_LEN, OVERFLOW_PLAN_LEN, OVERFLOW_SNAP,
    OVERFLOW_SCRIPT, TakenLazyEntry, kind_code,
};
use crate::error::{ErrorKind, JsError, Span};
use crate::heap::Heap;
use crate::parser::PError;
use crate::parser::ast::{FunctionKind, LazyBits};
use crate::value::ChunkId;

pub use crate::compiler::lazy_table::{
    FLAG_ARROW, FLAG_ASYNC, FLAG_GENERATOR, FLAG_STRICT, LazyContext, LazyEntry, LazyFunctionSpan,
    LazyMemStats, LazyPlan, LazyPolicy, LazyScript, LazyStore,
};
pub(crate) use crate::compiler::lazy_table::{EvalLazy, MIN_LAZY_EVAL_SOURCE};

#[cfg(test)]
pub(crate) use crate::compiler::lazy_table::force_from_env;

impl TakenLazyEntry {
    pub(crate) fn script(&self) -> u32 {
        if self.entry.script == OVERFLOW_SCRIPT {
            self.overflow.as_ref().map_or(0, |overflow| overflow.script)
        } else {
            u32::from(self.entry.script)
        }
    }
    pub(crate) fn length(&self) -> u16 {
        if self.entry.inline_length() == OVERFLOW_LEN {
            self.overflow.as_ref().map_or(0, |overflow| overflow.length)
        } else {
            self.entry.inline_length()
        }
    }
    pub(crate) fn plan_len(&self) -> u16 {
        if self.entry.inline_plan_len() == OVERFLOW_PLAN_LEN {
            self.overflow
                .as_ref()
                .map_or(0, |overflow| overflow.plan_len)
        } else {
            self.entry.inline_plan_len()
        }
    }
    pub(crate) fn priv_idx(&self) -> u16 {
        self.overflow
            .as_ref()
            .map_or(0, |overflow| overflow.priv_idx)
    }
    pub(crate) fn bytes(&self) -> usize {
        core::mem::size_of::<LazyEntry>() + usize::from(self.plan_len()) * 8
    }
}

impl LazyStore {
    fn snapshot_by_id(&self, snap_id: u16) -> Option<&Arc<LazyCompilerSnapshot>> {
        if snap_id == 0 || snap_id == OVERFLOW_SNAP {
            return None;
        }
        self.snapshots
            .get(snap_id as usize - 1)?
            .as_ref()
            .map(|slot| &slot.snapshot)
    }
    pub(crate) fn snapshot_of(
        &self,
        id: u32,
        entry: &LazyEntry,
    ) -> Option<&Arc<LazyCompilerSnapshot>> {
        if entry.snap_id == OVERFLOW_SNAP {
            return self.overflow.get(&id)?.compiler.as_ref();
        }
        self.snapshot_by_id(entry.snap_id)
    }
    pub(crate) fn snapshot_of_taken<'a>(
        &'a self,
        taken: &'a TakenLazyEntry,
    ) -> Option<&'a Arc<LazyCompilerSnapshot>> {
        if taken.entry.snap_id == OVERFLOW_SNAP {
            return taken.overflow.as_ref()?.compiler.as_ref();
        }
        self.snapshot_by_id(taken.entry.snap_id)
    }
    #[optimize(size)]
    pub(crate) fn add_snapshot(
        &mut self,
        snap: Option<Arc<LazyCompilerSnapshot>>,
    ) -> (u16, Option<Arc<LazyCompilerSnapshot>>) {
        let Some(snap) = snap else {
            return (0, None);
        };
        let last = self.last_snapshot;
        if last != 0
            && let Some(Some(slot)) = self.snapshots.get_mut(last as usize - 1)
            && Arc::ptr_eq(&slot.snapshot, &snap)
        {
            slot.live += 1;
            return (last, None);
        }
        if let Some(id) = self.snapshot_free.pop() {
            let slot = LazySnapshotSlot {
                snapshot: snap,
                live: 1,
            };
            self.snapshots[id as usize - 1] = Some(slot);
            self.last_snapshot = id;
            return (id, None);
        }
        if self.snapshots.len() < usize::from(OVERFLOW_SNAP) - 1 {
            let slot = LazySnapshotSlot {
                snapshot: snap,
                live: 1,
            };
            self.snapshots.push(Some(slot));
            let id = self.snapshots.len() as u16;
            self.last_snapshot = id;
            return (id, None);
        }
        (OVERFLOW_SNAP, Some(snap))
    }
    #[optimize(size)]
    pub(crate) fn release_snapshot(&mut self, snap_id: u16) {
        if snap_id == 0 || snap_id == OVERFLOW_SNAP {
            return;
        }
        let Some(slot) = self.snapshots.get_mut(snap_id as usize - 1) else {
            return;
        };
        let Some(entry) = slot.as_mut() else { return };
        entry.live = entry.live.saturating_sub(1);
        if entry.live != 0 {
            return;
        }
        *slot = None;
        self.snapshot_free.push(snap_id);
        if self.last_snapshot == snap_id {
            self.last_snapshot = 0;
        }
    }
}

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
    run: impl FnOnce(&mut crate::vm::Vm, &mut LazyStore) -> R,
) -> R {
    let mut store = core::mem::take(&mut vm.lazy_store);
    let result = run(vm, &mut store);
    vm.lazy_store = store;
    result
}

/// Parses and compiles a classic script from borrowed `&str` with the lazy store attached.
pub(crate) fn compile_script_source(
    vm: &mut crate::vm::Vm,
    source: &str,
) -> Result<ChunkId, JsError> {
    compile_script_with(vm, source, None, || source_text_from_str(source))
}

/// Parses and compiles a classic script from shared `SourceText` without copying its bytes.
/// Both `LazyStore` and `ChunkArena` retain clones of `source` on success.
pub(crate) fn compile_script_source_shared(
    vm: &mut crate::vm::Vm,
    source: &SourceText,
) -> Result<ChunkId, JsError> {
    compile_script_with(vm, source, Some(Arc::clone(source)), || Arc::clone(source))
}

fn compile_script_with(
    vm: &mut crate::vm::Vm,
    source: &str,
    source_text: Option<SourceText>,
    into_text: impl FnOnce() -> SourceText,
) -> Result<ChunkId, JsError> {
    let first = vm.chunks.mark();
    let preparse_min_bytes = if vm.lazy_policy.force {
        1
    } else {
        vm.lazy_policy.min_bytes
    };
    let rules = crate::parser::EvalRules {
        proposals: vm.proposals,
        preparse_min_bytes,
        source_text,
        ..Default::default()
    };
    vm.heap.ensure_parse_room(source.len());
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
        let script = store.reserve_script(source.len());
        let pending = crate::compiler::compile_script_in_vm_pending(
            &program,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            false,
            store,
            script,
        );
        vm.chunks.return_ast_arena(program.arena);
        let result = pending.and_then(|pending| {
            crate::compiler::buffers::finalize_detached(pending, &mut vm.heap, &mut vm.chunks)
                .map_err(PError::into_inner)
        });
        if result.is_ok() {
            let text = into_text();
            store.set_script_source(script, Arc::clone(&text));
            let sid = vm.chunks.add_source(first, &text);
            store.set_script_chunk_source(script, sid);
        } else {
            // Stubs that stay behind would later free entries that belong to other functions.
            // Those take over the numbers of the entries that go away here.
            vm.chunks.truncate(first);
            vm.chunks.body_bytes = vm.chunks.body_bytes.saturating_sub(store.undo_pending());
        }
        store.drop_empty_script(script);
        result
    })
}

/// Compiles a parsed dynamic function with the VM lazy store attached.
/// Shares `source` between the lazy store and chunk table without a script wrapper chunk.
pub(crate) fn compile_function_program(
    vm: &mut crate::vm::Vm,
    program: crate::parser::ast::Program,
    fn_id: crate::parser::ast::FnId,
    source: &SourceText,
) -> Result<ChunkId, JsError> {
    let first = vm.chunks.mark();
    let mut store = core::mem::take(&mut vm.lazy_store);
    store.proposals = vm.proposals;
    let script = store.add_script(Arc::clone(source));
    let result = crate::compiler::compile_function_in_vm(
        &program,
        fn_id,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
        &mut store,
        script,
    );
    vm.chunks.return_ast_arena(program.arena);
    if result.is_ok() {
        let sid = vm.chunks.add_source(first, source);
        store.set_script_chunk_source(script, sid);
    }
    if result.is_err() {
        // Stubs that stay behind would later free entries that belong to other functions.
        // Those take over the numbers of the entries that go away here.
        vm.chunks.truncate(first);
        vm.chunks.body_bytes = vm.chunks.body_bytes.saturating_sub(store.undo_pending());
    }
    store.drop_empty_script(script);
    vm.lazy_store = store;
    result
}

/// Compiles one deferred function's source slice and returns the new root chunk id.
#[optimize(size)]
pub(crate) fn compile_lazy_entry(
    store: &mut LazyStore,
    taken: &TakenLazyEntry,
    source_all: &str,
    heap: &mut Heap,
    atoms: &mut crate::atom::AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, JsError> {
    let _nesting = crate::nesting::start();
    let entry = &taken.entry;
    let start_u32 = entry.source_start;
    let end_u32 = entry.source_end;
    let kind = entry.kind();
    let flags = entry.parse_flags();
    let is_module = entry.ctx_flag(CTX_IS_MODULE);
    let allow_super = entry.ctx_flag(CTX_ALLOW_SUPER);
    let allow_super_call = entry.ctx_flag(CTX_ALLOW_SUPER_CALL);
    let allow_new_target = entry.ctx_flag(CTX_ALLOW_NEW_TARGET);
    let class_init = entry.ctx_flag(CTX_CLASS_INIT);
    let await_reserved = entry.ctx_flag(CTX_AWAIT_RESERVED);
    let yield_reserved = entry.ctx_flag(CTX_YIELD_RESERVED);
    let proposals = entry.ctx_flag(CTX_PROPOSALS);
    let patch_fields = entry.ctx_flag(CTX_PATCH_FIELDS);
    let privates = store.privates_of_taken(taken).to_vec();
    let compiler_snapshot = store.snapshot_of_taken(taken).cloned();
    let plan = store.plan_for_taken(taken);
    let entry_name = entry.name();
    let inferred_name = entry.inferred_name();
    let entry_length = taken.length();
    let chunk_flags = entry.chunk_flags();
    let entry_script = taken.script();
    store.begin();
    let start = start_u32 as usize;
    let end = end_u32 as usize;
    let source = source_all
        .get(start..end)
        .ok_or_else(|| internal("lazy function span out of bounds"))?;
    let mut prealloc = crate::compiler::buffers::PreallocBuffers::for_source(source.len());
    let strict = flags & FLAG_STRICT != 0;
    let preparse_min_bytes = if !privates.is_empty() || class_init {
        0
    } else if store.policy.force {
        1
    } else {
        store.policy.min_bytes
    };
    let rules = crate::parser::EvalRules {
        allow_super,
        allow_super_call,
        allow_new_target,
        class_init,
        privates,
        is_module,
        await_reserved,
        yield_reserved,
        decode_surrogates: false,
        proposals,
        skip_lazy_blocks: false,
        skip_lazy_refs: false,
        preparse_min_bytes,
        in_direct_eval: false,
        in_indirect_eval: false,
        source_text: None,
    };
    let is_ctor = chunk_flags & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR) != 0;
    let arena = chunks.take_ast_arena(source.len());
    let (parsed, delta) = match kind {
        FunctionKind::Method => {
            let params_off = method_params_offset(source)
                .filter(|&offset| offset > 0)
                .ok_or_else(|| internal("lazy method header has no parameter list"))?;
            let (wrapped, delta) = if is_ctor {
                let prefix = if chunk_flags & ChunkFlags::DERIVED_CTOR != 0 {
                    "(class extends 0{constructor"
                } else {
                    "(class{constructor"
                };
                let wrapped = format!("{prefix}{}}})", &source[params_off..]);
                let delta =
                    i64::from(start_u32) + i64::from(params_off as u32) - prefix.len() as i64;
                (wrapped, delta)
            } else {
                let mod_prefix = match (
                    chunk_flags & ChunkFlags::ASYNC != 0,
                    chunk_flags & ChunkFlags::GENERATOR != 0,
                ) {
                    (true, true) => "async*",
                    (true, false) => "async ",
                    (false, true) => "*",
                    (false, false) => "",
                };
                // Pad the synthetic key so wrapped method and implicit-return spans match source.
                // Guarded against short headers so `delta` never shifts a wrapped span negative.
                let pad = params_off.saturating_sub(mod_prefix.len()).max(1);
                let key = "m".repeat(pad);
                let header_len = 2 + mod_prefix.len() + pad;
                let wrapped = format!("({{{mod_prefix}{key}{}}})", &source[params_off..]);
                let delta = i64::from(start_u32) + i64::from(params_off as u32) - header_len as i64;
                (wrapped, delta)
            };
            let parsed = crate::parser::preparse::parse_lazy_entry_rules_with_scratch(
                &wrapped, atoms, strict, rules, arena,
            )
            .map_err(|error| shift_error(error, delta))?;
            (parsed, delta)
        }
        _ => {
            let origin_offset = match kind {
                FunctionKind::Expression => 1,
                FunctionKind::Arrow | FunctionKind::Declaration => wrapper_offset(source, flags),
                FunctionKind::Method => unreachable!(),
            };
            let delta = i64::from(start_u32) - i64::from(origin_offset);
            let parsed = if origin_offset == 0 {
                crate::parser::preparse::parse_lazy_entry_rules_with_scratch(
                    source, atoms, strict, rules, arena,
                )
            } else {
                crate::parser::preparse::parse_lazy_entry_rules_with_scratch(
                    &format!("({source})"),
                    atoms,
                    strict,
                    rules,
                    arena,
                )
            }
            .map_err(|error| shift_error(error, delta))?;
            (parsed, delta)
        }
    };
    let fn_id = find_function_id(&parsed)
        .ok_or_else(|| internal("lazy source did not contain a function"))?;
    let first_id = chunks.mark();
    let policy = store.policy;
    let result = crate::compiler::spill::compile_or_spill(
        heap,
        atoms,
        chunks,
        |heap, atoms, chunks, spill| {
            chunks.body_bytes = chunks.body_bytes.saturating_sub(store.undo_pending());
            let mut compiler = Compiler::new(
                &parsed.arena,
                &parsed.arena.strings,
                heap,
                atoms,
                chunks,
                spill,
            );
            compiler.lazy_script = entry_script;
            compiler.lazy_origin = delta;
            compiler.lazy_policy = policy;
            compiler.proposals = proposals;
            compiler.pending_lazy_plan = Some(Box::new(plan.clone()));
            let parent = match &compiler_snapshot {
                Some(snapshot) => {
                    compiler.restore_lazy_snapshot(snapshot, delta);
                    compiler.funcs.len().saturating_sub(1)
                }
                None => {
                    compiler.push_func(None, strict, false, Atom::INVALID);
                    0
                }
            };
            compiler.lazy_store = Some(core::mem::take(store));
            let extra_flags = chunk_flags
                & (ChunkFlags::METHOD | ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR);
            let pre_ptrs = if let Some(pre) = prealloc.take() {
                let ptrs = pre.ptrs;
                compiler.buffers.preload_next(pre);
                ptrs
            } else {
                (0, 0, 0)
            };
            let result = compiler.compile_function_chunk_pending(
                fn_id,
                parent,
                extra_flags,
                patch_fields,
                pre_ptrs,
            );
            *store = compiler.lazy_store.take().unwrap_or_default();
            result
        },
    );
    chunks.return_ast_arena(parsed.arena);
    let pending = result.map_err(|error| shift_error(error.into_inner(), delta))?;
    let chunk_id = crate::compiler::buffers::finalize_detached(pending, heap, chunks)
        .map_err(|error| shift_error(error.into_inner(), delta))?;
    if let Some(body) = chunks
        .get_mut(chunk_id)
        .and_then(|chunk| chunk.as_verified_mut())
    {
        body.set_name(entry_name);
        body.set_inferred_name(inferred_name);
        body.set_length(entry_length);
    }
    shift_chunk_spans(chunks, first_id, delta).map_err(PError::into_inner)?;
    if kind == FunctionKind::Method {
        let span = Span::new(start_u32, end_u32);
        if let Some(body) = chunks.get_mut(chunk_id).and_then(|c| c.as_verified_mut()) {
            body.set_source_span(span);
        }
        if !is_ctor {
            chunks.set_text_span(chunk_id, span);
        }
    }
    Ok(chunk_id)
}

/// Compiles the deferred function behind `lazy_id` into its stub chunk slot in place. A frame
/// that runs the stub refers to code that is gone after that, so the caller has to renew it.
#[optimize(size)]
#[inline(never)]
pub(crate) fn compile_lazy_at(
    vm: &mut crate::vm::Vm,
    lazy_id: u32,
    chunk_id: ChunkId,
) -> Result<(), JsError> {
    vm.heap.strings.clear_large_view();
    with_vm_store(vm, |vm, store| {
        let Some(taken) = store.take_entry(lazy_id) else {
            return Err(internal("invalid lazy function id"));
        };
        let script_id = taken.script();
        let Some((source, url, cached_sid)) = store.script_info(script_id) else {
            store.restore_entry(lazy_id, taken);
            return Err(internal("missing lazy script source"));
        };
        let first_new = vm.chunks.mark();
        let outcome = compile_lazy_entry(
            store,
            &taken,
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
            vm.chunks.body_bytes = vm.chunks.body_bytes.saturating_sub(store.undo_pending());
            vm.chunks.truncate(first_new);
            store.restore_entry(lazy_id, taken);
            return Err(error);
        }
        vm.lazy_compiled = vm.lazy_compiled.wrapping_add(1);
        vm.lazy_compiled_bytes = vm.lazy_compiled_bytes.wrapping_add(slice_len(&taken.entry));
        let sid = vm.chunks.ensure_source(cached_sid, &source, url.as_ref());
        store.set_script_chunk_source(script_id, sid);
        vm.chunks.set_chunk_source_id(chunk_id, sid);
        vm.chunks.set_since_source_id(first_new, sid);
        vm.chunks.body_bytes = vm.chunks.body_bytes.saturating_sub(taken.bytes());
        store.finish_taken(lazy_id, taken);
        Ok(())
    })
}

/// Compiles every still-deferred function without running it; test and measurement helper.
pub fn compile_all_lazy(vm: &mut crate::vm::Vm) -> Result<(usize, u64), JsError> {
    with_vm_store(vm, |vm, store| {
        let mut compiled = 0usize;
        let mut slice_bytes = 0u64;
        let mut cursor = 0usize;
        while let Some((lazy_id, entry)) = store
            .entries
            .iter()
            .enumerate()
            .skip(cursor)
            .find_map(|(index, entry)| entry.is_live().then_some((index as u32, *entry)))
        {
            cursor = lazy_id as usize + 1;
            let Some(source) = store.script_source(store.script_of(lazy_id, &entry)) else {
                return Err(internal("missing lazy script source"));
            };
            let taken = TakenLazyEntry {
                entry,
                overflow: store.overflow_clone(lazy_id),
            };
            slice_bytes += slice_len(&taken.entry);
            compile_lazy_entry(
                store,
                &taken,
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
    u64::from(entry.source_end.saturating_sub(entry.source_start))
}

fn lazy_span_flags(func: &crate::parser::ast::FunctionAst, strict: bool) -> u16 {
    (if strict { FLAG_STRICT } else { 0 })
        | (if func.is_arrow { FLAG_ARROW } else { 0 })
        | (if func.is_generator { FLAG_GENERATOR } else { 0 })
        | (if func.is_async { FLAG_ASYNC } else { 0 })
}

impl<'a> Compiler<'a> {
    fn short_needs_no_snapshot(&self, fn_id: crate::parser::ast::FnId, parent: usize) -> bool {
        let func = &self.arena.functions[fn_id.0 as usize];
        let no_refs = func.lazy.has(LazyBits::NO_REFS);
        let refs = self.lazy_stub_refs(func.free_refs, parent, func.is_arrow, no_refs);
        for &atom in refs.as_ref() {
            if atom == Atom::INVALID {
                continue;
            }
            if self
                .lookup_binding_from(parent, atom)
                .is_some_and(|binding| !binding.global)
            {
                return false;
            }
        }
        self.can_omit_snapshot(parent, refs.as_ref(), func.is_arrow)
    }

    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn lazy_eligible(
        &self,
        fn_id: crate::parser::ast::FnId,
        parent: usize,
        extra_flags: u16,
    ) -> bool {
        let Some(store) = self.lazy_store.as_ref() else {
            return false;
        };
        let func = &self.arena.functions[fn_id.0 as usize];
        let bits = func.lazy;
        const ALLOWED_EXTRA: u16 =
            ChunkFlags::METHOD | ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR;
        if !bits.has(LazyBits::ALLOWED)
            || bits.has(LazyBits::DYNAMIC)
            || (extra_flags & !ALLOWED_EXTRA) != 0
        {
            return false;
        }
        let policy = self.lazy_policy;
        if !policy.force && bits.has(LazyBits::IMMEDIATE) && !bits.has(LazyBits::PREPARSED) {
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
        if full_end as usize > script.len {
            return false;
        }
        if func.kind == FunctionKind::Method && !script.source.is_empty() {
            let Some(slice) = script.source.get(full_start as usize..full_end as usize) else {
                return false;
            };
            if !method_params_offset(slice).is_some_and(|offset| offset > 0) {
                return false;
            }
        }
        if policy.force
            || bits.has(LazyBits::PREPARSED)
            || full_end - full_start >= policy.min_bytes
        {
            return true;
        }
        // Short unrun functions in large scripts are smaller as 40-byte lazy stubs than compiled
        // chunks, but only when they need neither an upvalue plan nor a compiler snapshot.
        script.len >= crate::parser::preparse::MIN_PREPARSE_SOURCE
            && policy.min_bytes <= crate::vm::Vm::DEFAULT_LAZY_MIN_BYTES
            && full_end > full_start
            && self.short_needs_no_snapshot(fn_id, parent)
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
        let result = if self.lazy_store.is_some() && self.lazy_eligible(fn_id, parent, extra_flags)
        {
            self.compile_lazy_child_function(fn_id, parent, extra_flags)
        } else {
            self.compile_function_chunk(fn_id, parent, extra_flags)
        };
        if result.is_err() {
            self.unwind_child_func(parent);
        }
        result
    }

    #[inline]
    pub(crate) fn compile_constructor_function(
        &mut self,
        fn_id: crate::parser::ast::FnId,
        parent: usize,
        extra_flags: u16,
        init_fields: bool,
    ) -> Result<ChunkId, PError> {
        let result = if self.lazy_store.is_some() && self.lazy_eligible(fn_id, parent, extra_flags)
        {
            self.make_lazy_stub(fn_id, parent, extra_flags, init_fields)
        } else {
            self.compile_function_chunk_with_fields(fn_id, parent, extra_flags, init_fields)
        };
        if result.is_err() {
            self.unwind_child_func(parent);
        }
        result
    }

    #[cold]
    #[inline(never)]
    fn unwind_child_func(&mut self, parent: usize) {
        self.funcs.truncate(parent + 1);
        self.snapshot_cache.truncate(self.funcs.len());
        self.cur = parent;
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn compile_lazy_child_function(
        &mut self,
        fn_id: crate::parser::ast::FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, PError> {
        self.make_lazy_stub(fn_id, parent, extra_flags, false)
    }

    #[optimize(size)]
    pub(crate) fn make_lazy_stub(
        &mut self,
        fn_id: crate::parser::ast::FnId,
        parent: usize,
        extra_flags: u16,
        init_fields: bool,
    ) -> Result<ChunkId, PError> {
        let func = &self.arena.functions[fn_id.0 as usize];
        let span = func.span;
        let name = func.name.unwrap_or(Atom::INVALID);
        let is_arrow = func.is_arrow;
        let strict = func.strict || self.funcs[parent].strict;
        let bits = func.lazy;
        let params = func.params;
        let no_refs = bits.has(LazyBits::NO_REFS);
        let refs = self.lazy_stub_refs(func.free_refs, parent, is_arrow, no_refs);
        let func_kind = func.kind;
        let parse_flags = lazy_span_flags(func, strict);
        let (full_start, full_end) = shifted_bounds(span, self.lazy_origin)
            .ok_or_else(|| internal("lazy span out of range"))?;
        if params.len as usize > crate::compiler::bytecode::MAX_PARAM_COUNT {
            return Err(internal("too many function parameters").into());
        }
        let length = u16::try_from(self.function_length(params))
            .map_err(|_| internal("too many function parameters"))?;
        let chunk_flags =
            extra_flags | (parse_flags & (FLAG_STRICT | FLAG_ARROW | FLAG_GENERATOR | FLAG_ASYNC));
        let mut binding_ids: SmallVec<[u32; 8]> = SmallVec::new();
        let mut descs: Vec<UpvalueDesc> = Vec::new();
        for &atom in refs.as_ref() {
            if atom == Atom::INVALID {
                continue;
            }
            let Some(binding) = self.lookup_binding_from(parent, atom) else {
                continue;
            };
            if binding.global || binding_ids.contains(&binding.id) {
                continue;
            }
            let slot = binding.wide_slot.unwrap_or(u16::from(binding.reg));
            let desc = if parent == binding.owner {
                self.mark_captured(parent, binding.id);
                UpvalueDesc {
                    is_local: true,
                    index: slot,
                }
            } else {
                let parent_slot = self.ensure_upvalue(parent, binding.owner, binding.id, slot)?;
                UpvalueDesc {
                    is_local: false,
                    index: parent_slot,
                }
            };
            if descs.len() >= u16::MAX as usize {
                return Err(internal("upvalue table overflow").into());
            }
            binding_ids.push(binding.id);
            descs.push(desc);
        }
        let compiler_snapshot = self.lazy_stub_snapshot(
            parent,
            refs.as_ref(),
            is_arrow,
            no_refs,
            binding_ids.is_empty(),
        );
        drop(refs);
        let privates: SmallVec<[Atom; 8]> =
            if self.private_scopes.iter().any(|frame| !frame.is_empty()) {
                self.private_scopes
                    .iter()
                    .flatten()
                    .map(|&(raw, _)| raw)
                    .collect()
            } else {
                SmallVec::new()
            };
        let ctx_bits = (if bits.has(LazyBits::IS_MODULE) {
            CTX_IS_MODULE
        } else {
            0
        }) | (if bits.has(LazyBits::ALLOW_SUPER) {
            CTX_ALLOW_SUPER
        } else {
            0
        }) | (if bits.has(LazyBits::ALLOW_SUPER_CALL) {
            CTX_ALLOW_SUPER_CALL
        } else {
            0
        }) | (if bits.has(LazyBits::IN_FUNCTION) {
            CTX_ALLOW_NEW_TARGET
        } else {
            0
        }) | (if bits.has(LazyBits::CLASS_INIT) {
            CTX_CLASS_INIT
        } else {
            0
        }) | (if bits.has(LazyBits::AWAIT_RESERVED) {
            CTX_AWAIT_RESERVED
        } else {
            0
        }) | (if bits.has(LazyBits::YIELD_RESERVED) {
            CTX_YIELD_RESERVED
        } else {
            0
        }) | (if self.proposals { CTX_PROPOSALS } else { 0 })
            | (if init_fields { CTX_PATCH_FIELDS } else { 0 })
            | (kind_code(func_kind) << 15);
        let script = self.lazy_script;
        let Some(store) = self.lazy_store.as_mut() else {
            return Err(internal("missing lazy store").into());
        };
        let (plan_start, plan_len) = store.push_plan(&binding_ids, &descs);
        let priv_idx = store.push_privates(&privates).map_err(PError::from)?;
        let entry = NewLazyEntry {
            script,
            source_start: full_start,
            source_end: full_end,
            name,
            compiler: compiler_snapshot,
            plan_start,
            plan_len,
            chunk_flags,
            ctx_bits,
            length,
            priv_idx,
        };
        let (lazy_id, bytes) = store.add_entry(entry);
        let id = self.chunks.push_lazy(lazy_id);
        self.chunks.body_bytes += bytes;
        Ok(id)
    }
}

#[cfg(test)]
#[path = "lazy_store_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "lazy_preparse_tests.rs"]
mod preparse_tests;
