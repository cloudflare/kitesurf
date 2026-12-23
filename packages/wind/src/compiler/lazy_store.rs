// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred function compilation: per-VM lazy entries, stub chunks, and compilation.

use std::sync::Arc;

use rustc_hash::FxHashSet;

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkArena, ChunkBody, ChunkFlags, Opcode, UpvalueDesc, encode_abx, trim_list,
};
use crate::compiler::emit::Compiler;
use crate::compiler::lazy::{LazyCompilerSnapshot, find_function_id, shift_chunk_spans, wrapper_offset};
use crate::compiler::lazy_free::{SpecialAtoms, free_reference_atoms};
use crate::compiler::verify_chunk;
use crate::error::{ErrorKind, JsError, Span};
use crate::heap::Heap;
use crate::parser::PError;
use crate::parser::ast::{FunctionKind, LazyBits};
use crate::parser::parse_script_rules;
use crate::value::ChunkId;

/// Eval sources shorter than this compile eagerly. Deferred entries are not freed when a closure
/// is collected, so a page that calls eval with many small sources would keep each source text.
pub(crate) const MIN_LAZY_EVAL_SOURCE: usize = 4096;

/// Lazy compilation settings for an eval source that may defer its functions.
pub(crate) struct EvalLazy<'a> {
    pub(crate) store: &'a mut Box<LazyStore>,
    pub(crate) script: u32,
    pub(crate) policy: LazyPolicy,
    pub(crate) proposals: bool,
}

pub const FLAG_STRICT: u16 = ChunkFlags::STRICT;
pub const FLAG_ARROW: u16 = ChunkFlags::ARROW;
pub const FLAG_GENERATOR: u16 = ChunkFlags::GENERATOR;
pub const FLAG_ASYNC: u16 = ChunkFlags::ASYNC;

/// Enclosing parse context needed to compile a deferred function slice.
#[derive(Clone, Debug, Default)]
pub struct LazyContext {
    pub is_module: bool,
    pub allow_super: bool,
    pub allow_super_call: bool,
    pub allow_new_target: bool,
    pub class_init: bool,
    pub await_reserved: bool,
    pub yield_reserved: bool,
    pub privates: Vec<Atom>,
    pub compiler: Option<Arc<LazyCompilerSnapshot>>,
    pub proposals: bool,
}

/// Deferred function extent and summary flags stored in a lazy entry.
#[derive(Clone, Debug)]
pub struct LazyFunctionSpan {
    pub source_start: u32,
    pub source_end: u32,
    pub flags: u16,
    pub param_count: u16,
    pub context: LazyContext,
    pub kind: FunctionKind,
}

/// Thresholds and test switches for deferring function compilation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LazyPolicy {
    /// Minimum function slice size in bytes.
    pub min_bytes: u32,
    /// Defers every eligible function, ignoring size and immediate calls.
    pub force: bool,
}

/// Unit-test switch: forces lazy compilation when `WIND_FORCE_LAZY` is set.
#[cfg(test)]
pub(crate) fn force_from_env() -> bool {
    static FORCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FORCE.get_or_init(|| std::env::var_os("WIND_FORCE_LAZY").is_some())
}

/// A planned upvalue list for one deferred function: pairs map binding ids to slots.
#[derive(Clone, Debug, Default)]
pub struct LazyPlan {
    pub pairs: Vec<(u32, u16)>,
    pub descs: Vec<UpvalueDesc>,
}

/// One script's shared source text and its live deferred function count.
#[derive(Clone, Debug)]
pub struct LazyScript {
    pub source: Arc<str>,
    pub live: u32,
}

/// One deferred function: source span, parse context, snapshot, and upvalue plan.
#[derive(Clone, Debug)]
pub struct LazyEntry {
    pub script: u32,
    pub span: LazyFunctionSpan,
    pub chunk_flags: u16,
    pub name: Atom,
    pub length: u16,
    pub param_count: u16,
    pub plan: LazyPlan,
}

/// All deferred functions and retained script sources for one VM.
#[derive(Clone, Debug, Default)]
pub struct LazyStore {
    pub scripts: Vec<Option<LazyScript>>,
    pub entries: Vec<Option<Box<LazyEntry>>>,
    pub policy: LazyPolicy,
    pub created: u64,
    pub proposals: bool,
    script_free: Vec<u32>,
    entry_free: Vec<u32>,
    /// Entries of the compilation that runs now. If it fails, they go away with its chunks.
    pending: Vec<u32>,
}

/// Retained bytes for lazy entries and shared snapshots.
#[derive(Clone, Copy, Debug, Default)]
pub struct LazyMemStats {
    pub live_entries: u64,
    pub script_bytes: u64,
    pub entry_bytes: u64,
    pub snapshot_count: u64,
    pub snapshot_bytes: u64,
}

impl LazyStore {
    /// Reserves a script slot for `source`.
    pub fn add_script(&mut self, source: Arc<str>) -> u32 {
        if let Some(index) = self.script_free.pop()
            && let Some(slot) = self.scripts.get_mut(index as usize)
        {
            *slot = Some(LazyScript { source, live: 0 });
            return index;
        }
        let index = self.scripts.len() as u32;
        self.scripts.push(Some(LazyScript { source, live: 0 }));
        index
    }

    /// Releases an empty script slot after compilation.
    pub fn drop_empty_script(&mut self, script: u32) {
        let empty = self
            .scripts
            .get(script as usize)
            .and_then(|slot| slot.as_ref())
            .is_some_and(|s| s.live == 0);
        if empty {
            self.clear_script(script);
        }
    }

    fn clear_script(&mut self, script: u32) {
        if let Some(slot) = self.scripts.get_mut(script as usize)
            && slot.take().is_some()
        {
            self.script_free.push(script);
        }
    }

    /// Forgets the entries of a compilation that failed.
    pub(crate) fn undo_pending(&mut self) {
        for id in std::mem::take(&mut self.pending) {
            let Some(entry) = self.take_entry(id) else {
                continue;
            };
            self.entry_free.push(id);
            if let Some(Some(script)) = self.scripts.get_mut(entry.script as usize) {
                script.live = script.live.saturating_sub(1);
            }
        }
    }

    /// Starts a new compilation. The entries of the one before stay.
    pub(crate) fn begin(&mut self) {
        self.pending.clear();
    }

    pub fn add_entry(&mut self, entry: LazyEntry) -> u32 {
        self.created = self.created.wrapping_add(1);
        if let Some(slot) = self.scripts.get_mut(entry.script as usize)
            && let Some(script) = slot.as_mut()
        {
            script.live = script.live.saturating_add(1);
        }
        if let Some(id) = self.entry_free.pop()
            && let Some(slot) = self.entries.get_mut(id as usize)
        {
            *slot = Some(Box::new(entry));
            self.pending.push(id);
            return id;
        }
        let id = self.entries.len() as u32;
        self.entries.push(Some(Box::new(entry)));
        self.pending.push(id);
        id
    }

    pub fn take_entry(&mut self, id: u32) -> Option<Box<LazyEntry>> {
        self.entries
            .get_mut(id as usize)
            .and_then(|slot| slot.take())
    }

    /// Returns `id` to the free list after its stub has been replaced.
    pub fn free_entry(&mut self, id: u32) {
        if self
            .entries
            .get(id as usize)
            .is_some_and(|slot| slot.is_none())
        {
            self.entry_free.push(id);
        }
    }

    /// Drops a function that can never be called, because its stub was freed.
    /// The text of the script goes with the last one.
    pub(crate) fn forget(&mut self, id: u32) {
        if let Some(entry) = self.take_entry(id) {
            self.free_entry(id);
            self.release_script(entry.script);
        }
    }

    /// Gives back what a burst of late functions has left behind the last one that is alive. No
    /// compilation is running then, so nothing has to be undone any more.
    pub(crate) fn trim(&mut self) {
        self.pending = Vec::new();
        cut(&mut self.entries, &mut self.entry_free);
        cut(&mut self.scripts, &mut self.script_free);
    }

    #[cfg(all(test, not(feature = "gc_zeal")))]
    pub(crate) fn capacity_bytes(&self) -> usize {
        let ids =
            self.entry_free.capacity() + self.script_free.capacity() + self.pending.capacity();
        self.entries.capacity() * size_of::<Option<Box<LazyEntry>>>()
            + self.scripts.capacity() * size_of::<Option<LazyScript>>()
            + ids * size_of::<u32>()
    }

    /// Restores a taken entry so a failed first call can retry.
    pub fn restore_entry(&mut self, id: u32, entry: Box<LazyEntry>) {
        if let Some(slot) = self.entries.get_mut(id as usize) {
            *slot = Some(entry);
        }
    }

    pub fn script_source(&self, script: u32) -> Option<Arc<str>> {
        self.scripts
            .get(script as usize)
            .and_then(|slot| slot.as_ref())
            .map(|s| Arc::clone(&s.source))
    }

    pub fn release_script(&mut self, script: u32) {
        let clear = if let Some(slot) = self.scripts.get_mut(script as usize)
            && let Some(s) = slot.as_mut()
        {
            s.live = s.live.saturating_sub(1);
            s.live == 0
        } else {
            false
        };
        if clear {
            self.clear_script(script);
        }
    }

    /// Returns approximate retained bytes and live counts for measurement.
    pub fn mem_stats(&self) -> LazyMemStats {
        let mut stats = LazyMemStats::default();
        let mut seen: FxHashSet<usize> = FxHashSet::default();
        for script in self.scripts.iter().flatten() {
            if script.live > 0 {
                stats.script_bytes += script.source.len() as u64;
            }
        }
        for entry in self.entries.iter().flatten() {
            stats.live_entries += 1;
            stats.entry_bytes += std::mem::size_of::<LazyEntry>() as u64;
            stats.entry_bytes += (entry.plan.pairs.capacity() * 6) as u64;
            stats.entry_bytes += (entry.plan.descs.capacity() * 4) as u64;
            stats.entry_bytes += (entry.span.context.privates.capacity() * 4) as u64;
            if let Some(snapshot) = &entry.span.context.compiler {
                let ptr = Arc::as_ptr(snapshot) as usize;
                if seen.insert(ptr) {
                    stats.snapshot_count += 1;
                    stats.snapshot_bytes += snapshot_bytes(snapshot);
                }
            }
        }
        stats
    }

    pub fn visit_atoms(&self, visit: &mut impl FnMut(Atom)) {
        for entry in self.entries.iter().flatten() {
            for &atom in &entry.span.context.privates {
                visit(atom);
            }
            if let Some(snapshot) = &entry.span.context.compiler {
                visit_snapshot_atoms(snapshot, visit);
            }
        }
    }
}

fn cut<T>(slots: &mut Vec<Option<T>>, free: &mut Vec<u32>) {
    let len = slots
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |at| at + 1);
    if len < slots.len() {
        slots.truncate(len);
        free.retain(|&id| (id as usize) < len);
        trim_list(slots);
        trim_list(free);
    }
}

fn snapshot_bytes(snapshot: &LazyCompilerSnapshot) -> u64 {
    let mut bytes = std::mem::size_of::<LazyCompilerSnapshot>() as u64;
    for parent in &snapshot.parents {
        bytes += std::mem::size_of::<crate::compiler::lazy::LazyParentSnapshot>() as u64;
        for frame in &parent.scopes {
            bytes += std::mem::size_of::<crate::compiler::scope::ScopeSnapshot>() as u64;
            bytes += (frame.bindings.capacity()
                * std::mem::size_of::<crate::compiler::scope::Binding>())
                as u64;
        }
        bytes += (parent.dynamic_scopes.capacity() * 16) as u64;
        bytes += (parent.eval.eval_vars.capacity() * 4) as u64;
        bytes += (parent.const_regs.capacity() * 16) as u64;
    }
    for frame in &snapshot.private_scopes {
        bytes += (frame.capacity() * 8) as u64;
    }
    bytes += (snapshot.private_scopes.capacity() * 24) as u64;
    bytes += (snapshot.const_atoms.capacity() * 4) as u64;
    bytes
}

fn visit_snapshot_atoms(snapshot: &LazyCompilerSnapshot, visit: &mut impl FnMut(Atom)) {
    for parent in &snapshot.parents {
        for frame in &parent.scopes {
            for binding in &frame.bindings {
                visit(binding.atom);
            }
        }
    }
    for frame in &snapshot.private_scopes {
        for &(raw, hidden) in frame {
            visit(raw);
            visit(hidden);
        }
    }
    for &atom in &snapshot.const_atoms {
        visit(atom);
    }
}

impl LazyCompilerSnapshot {
    pub(crate) fn shift(&mut self, delta: i64) {
        if delta == 0 {
            return;
        }
        for parent in &mut self.parents {
            for frame in &mut parent.scopes {
                for binding in &mut frame.bindings {
                    let position = i64::from(binding.init_pos) + delta;
                    binding.init_pos = position.clamp(0, i64::from(u32::MAX)) as u32;
                }
            }
        }
    }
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
    run: impl FnOnce(&mut crate::vm::Vm, &mut Box<LazyStore>) -> R,
) -> R {
    let mut store = std::mem::take(&mut vm.lazy_store);
    let result = run(vm, &mut store);
    vm.lazy_store = store;
    result
}

/// Parses and compiles a classic script with the VM lazy store attached.
pub(crate) fn compile_script_source(
    vm: &mut crate::vm::Vm,
    source: &str,
) -> Result<ChunkId, JsError> {
    let first = vm.chunks.mark();
    let program =
        crate::parser::parse_script_with_proposals(source, &mut vm.atoms, false, vm.proposals)?;
    let mut store = std::mem::take(&mut vm.lazy_store);
    store.proposals = vm.proposals;
    let text: Arc<str> = Arc::from(source);
    let script = store.add_script(Arc::clone(&text));
    let result = crate::compiler::compile_script_in_vm(
        &program,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
        false,
        &mut store,
        script,
    );
    if result.is_ok() {
        vm.chunks.add_source(first, &text);
    }
    if result.is_err() {
        // Stubs that stay behind would later free entries that belong to other functions.
        // Those take over the numbers of the entries that go away here.
        vm.chunks.truncate(first);
        store.undo_pending();
    }
    store.drop_empty_script(script);
    vm.lazy_store = store;
    result
}

/// Compiles a parsed dynamic function with the VM lazy store attached.
/// Shares `source` between the lazy store and chunk table without a script wrapper chunk.
pub(crate) fn compile_function_program(
    vm: &mut crate::vm::Vm,
    program: &crate::parser::ast::Program,
    fn_id: crate::parser::ast::FnId,
    source: &str,
) -> Result<ChunkId, JsError> {
    let first = vm.chunks.mark();
    let mut store = std::mem::take(&mut vm.lazy_store);
    store.proposals = vm.proposals;
    let text: Arc<str> = Arc::from(source);
    let script = store.add_script(Arc::clone(&text));
    let result = crate::compiler::compile_function_in_vm(
        program,
        fn_id,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
        &mut store,
        script,
    );
    if result.is_ok() {
        vm.chunks.add_source(first, &text);
    }
    if result.is_err() {
        // Stubs that stay behind would later free entries that belong to other functions.
        // Those take over the numbers of the entries that go away here.
        vm.chunks.truncate(first);
        store.undo_pending();
    }
    store.drop_empty_script(script);
    vm.lazy_store = store;
    result
}

/// Compiles one deferred function's source slice and returns the new root chunk id.
pub(crate) fn compile_lazy_entry(
    store: &mut Box<LazyStore>,
    entry: &LazyEntry,
    source_all: &str,
    heap: &mut Heap,
    atoms: &mut crate::atom::AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, JsError> {
    let _nesting = crate::nesting::start();
    store.begin();
    let span = &entry.span;
    let start = span.source_start as usize;
    let end = span.source_end as usize;
    if start > end || end > source_all.len() {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "lazy function span out of bounds",
        ));
    }
    let source = &source_all[start..end];
    let strict = span.flags & FLAG_STRICT != 0;
    let context = &span.context;
    let origin_offset = match span.kind {
        FunctionKind::Expression => 1,
        FunctionKind::Arrow | FunctionKind::Declaration => wrapper_offset(source, span.flags),
        FunctionKind::Method => 0,
    };
    let delta = i64::from(span.source_start) - i64::from(origin_offset);
    let rules = crate::parser::EvalRules {
        allow_super: context.allow_super,
        allow_super_call: context.allow_super_call,
        allow_new_target: context.allow_new_target,
        class_init: context.class_init,
        privates: context.privates.clone(),
        is_module: context.is_module,
        await_reserved: context.await_reserved,
        yield_reserved: context.yield_reserved,
        decode_surrogates: false,
        proposals: context.proposals,
    };
    let wrapped;
    let parsed = if origin_offset == 0 {
        parse_script_rules(source, atoms, strict, rules)
    } else {
        wrapped = format!("({source})");
        parse_script_rules(&wrapped, atoms, strict, rules)
    }
    .map_err(|error| shift_error(error, delta))?;
    let fn_id = find_function_id(&parsed).ok_or_else(|| {
        JsError::new(
            ErrorKind::InternalError,
            "lazy source did not contain a function",
        )
    })?;
    let first_id = chunks.mark();
    let policy = store.policy;
    let proposals = context.proposals;
    let result = crate::compiler::spill::compile_or_spill(
        heap,
        atoms,
        chunks,
        |heap, atoms, chunks, spill| {
            store.undo_pending();
            let mut compiler = Compiler::new(
                &parsed.arena,
                &parsed.arena.strings,
                heap,
                atoms,
                chunks,
                spill,
            );
            compiler.lazy_script = entry.script;
            compiler.lazy_origin = delta;
            compiler.lazy_policy = policy;
            compiler.proposals = proposals;
            compiler.pending_lazy_plan = Some(Box::new(entry.plan.clone()));
            let parent = match &span.context.compiler {
                Some(snapshot) => {
                    compiler.restore_lazy_snapshot(snapshot.as_ref(), delta);
                    compiler.funcs.len().saturating_sub(1)
                }
                None => {
                    compiler.push_func(None, false, false, Atom::INVALID);
                    0
                }
            };
            compiler.lazy_store = Some(std::mem::take(store));
            let result = compiler.compile_function_chunk(fn_id, parent, 0);
            *store = compiler.lazy_store.take().unwrap_or_default();
            result
        },
    );
    let chunk_id = result.map_err(|error| shift_error(error.into_inner(), delta))?;
    if let Some(body) = chunks
        .get_mut(chunk_id)
        .and_then(|entry| entry.as_resident_mut())
    {
        body.name = entry.name;
        body.length = entry.length;
        body.param_count = entry.param_count;
    }
    shift_chunk_spans(chunks, first_id, delta).map_err(PError::into_inner)?;
    if let Some(body) = chunks.get(chunk_id).and_then(|entry| entry.as_resident()) {
        verify_chunk(body)?;
    }
    Ok(chunk_id)
}

/// Compiles the deferred function behind `lazy_id` into its stub chunk slot in place. A frame
/// that runs the stub refers to code that is gone after that, so the caller has to renew it.
pub(crate) fn compile_lazy_at(
    vm: &mut crate::vm::Vm,
    lazy_id: u32,
    chunk_id: ChunkId,
) -> Result<(), JsError> {
    with_vm_store(vm, |vm, store| {
        let Some(entry) = store.take_entry(lazy_id) else {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "invalid lazy function id",
            ));
        };
        let Some(source) = store.script_source(entry.script) else {
            store.restore_entry(lazy_id, entry);
            return Err(JsError::new(
                ErrorKind::InternalError,
                "missing lazy script source",
            ));
        };
        let script = entry.script;
        let url = vm
            .chunks
            .get(chunk_id)
            .and_then(|chunk| chunk.source_url.clone());
        let first_new = vm.chunks.mark();
        // A page can call a function that does not compile again and again.
        let undo = |vm: &mut crate::vm::Vm, store: &mut Box<LazyStore>, entry| {
            store.undo_pending();
            vm.chunks.truncate(first_new);
            store.restore_entry(lazy_id, entry);
        };
        let compiled = compile_lazy_entry(
            store,
            entry.as_ref(),
            &source,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
        );
        let root = match compiled {
            Ok(root) => root,
            Err(error) => {
                undo(vm, store, entry);
                return Err(error);
            }
        };
        if !vm.chunks.replace_lazy_chunk(chunk_id, root) {
            undo(vm, store, entry);
            return Err(JsError::new(
                ErrorKind::InternalError,
                "lazy chunk replacement failed",
            ));
        }
        vm.lazy_compiled = vm.lazy_compiled.wrapping_add(1);
        vm.lazy_compiled_bytes = vm.lazy_compiled_bytes.wrapping_add(u64::from(
            entry
                .span
                .source_end
                .saturating_sub(entry.span.source_start),
        ));
        if let Some(url) = url {
            vm.chunks.set_source_url(first_new, url);
        }
        vm.chunks.set_source_text(first_new, &source);
        store.free_entry(lazy_id);
        store.release_script(script);
        Ok(())
    })
}

/// Compiles every still-deferred function without running it; test and measurement helper.
pub fn compile_all_lazy(vm: &mut crate::vm::Vm) -> Result<(usize, u64), JsError> {
    with_vm_store(vm, |vm, store| {
        let mut compiled = 0usize;
        let mut slice_bytes = 0u64;
        let mut cursor = 0usize;
        while let Some(lazy_id) = store
            .entries
            .iter()
            .enumerate()
            .skip(cursor)
            .find_map(|(index, slot)| slot.as_ref().map(|_| index as u32))
        {
            cursor = lazy_id as usize + 1;
            let Some(entry) = store.entries[lazy_id as usize]
                .as_ref()
                .map(|entry| (**entry).clone())
            else {
                continue;
            };
            let Some(source) = store.script_source(entry.script) else {
                return Err(JsError::new(
                    ErrorKind::InternalError,
                    "missing lazy script source",
                ));
            };
            slice_bytes += u64::from(
                entry
                    .span
                    .source_end
                    .saturating_sub(entry.span.source_start),
            );
            compile_lazy_entry(
                store,
                &entry,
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

fn lazy_span_flags(func: &crate::parser::ast::FunctionAst, strict: bool) -> u16 {
    let mut flags = 0u16;
    if strict {
        flags |= FLAG_STRICT;
    }
    if func.is_arrow {
        flags |= FLAG_ARROW;
    }
    if func.is_generator {
        flags |= FLAG_GENERATOR;
    }
    if func.is_async {
        flags |= FLAG_ASYNC;
    }
    flags
}

impl<'a> Compiler<'a> {
    pub(crate) fn lazy_eligible(&self, fn_id: crate::parser::ast::FnId, extra_flags: u16) -> bool {
        let Some(store) = self.lazy_store.as_ref() else {
            return false;
        };
        let func = &self.arena.functions[fn_id.0 as usize];
        let bits = func.lazy;
        if !bits.has(LazyBits::ALLOWED) || bits.has(LazyBits::DYNAMIC) {
            return false;
        }
        if func.is_generator || func.is_async {
            return false;
        }
        if extra_flags != 0 {
            return false;
        }
        let policy = self.lazy_policy;
        if !policy.force && bits.has(LazyBits::IMMEDIATE) {
            return false;
        }
        let full_start = i64::from(func.span.start) + self.lazy_origin;
        let full_end = i64::from(func.span.end) + self.lazy_origin;
        if full_start < 0 || full_end < full_start || full_end > i64::from(u32::MAX) {
            return false;
        }
        let Some(script) = store
            .scripts
            .get(self.lazy_script as usize)
            .and_then(|slot| slot.as_ref())
        else {
            return false;
        };
        if full_end as usize > script.source.len() {
            return false;
        }
        if policy.force {
            return true;
        }
        (full_end - full_start) as u32 >= policy.min_bytes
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
        if self.lazy_eligible(fn_id, extra_flags) {
            return self.compile_lazy_child_function(fn_id, parent, extra_flags);
        }
        let result = self.compile_function_chunk(fn_id, parent, extra_flags);
        if result.is_err() {
            self.funcs.truncate(parent + 1);
            self.cur = parent;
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
        let result = self.make_lazy_stub(fn_id, parent, extra_flags);
        if result.is_err() {
            self.funcs.truncate(parent + 1);
            self.cur = parent;
        }
        result
    }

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
        let refs = self.arena.names(func.lazy_refs).to_vec();
        let func_kind = func.kind;
        let parse_flags = lazy_span_flags(func, strict);
        let free_refs = free_reference_atoms(
            self.arena,
            self.atoms,
            func,
            SpecialAtoms {
                this: self.atom_this,
                arguments: self.atom_arguments,
                new_target: self.atom_new_target,
            },
        )?;
        let length = self.function_length(params) as u16;
        let param_count = u16::try_from(params.len)
            .map_err(|_| PError::new(ErrorKind::InternalError, "too many function parameters"))?;
        let mut chunk_flags = extra_flags;
        if strict {
            chunk_flags |= ChunkFlags::STRICT;
        }
        if is_arrow {
            chunk_flags |= ChunkFlags::ARROW;
        }
        let privates: Vec<Atom> = self
            .private_scopes
            .iter()
            .flatten()
            .map(|&(raw, _)| raw)
            .collect();
        self.push_func(Some(parent), strict, is_arrow, name);
        let child_idx = self.cur;
        let mut plan = LazyPlan::default();
        let mut result: Result<(), PError> = Ok(());
        let mut seen = FxHashSet::default();
        for &atom in &refs {
            if atom == Atom::INVALID || !seen.insert(atom) {
                continue;
            }
            if !free_refs.contains(&atom) {
                continue;
            }
            if !is_arrow
                && (atom == self.atom_this
                    || atom == self.atom_arguments
                    || atom == self.atom_new_target)
            {
                continue;
            }
            let mut cursor = Some(parent);
            let mut found = None;
            while let Some(index) = cursor {
                if let Some(binding) = self.find_in_func_scopes(index, atom) {
                    found = Some(binding);
                    break;
                }
                cursor = self.funcs.get(index).and_then(|ctx| ctx.parent);
            }
            let Some(binding) = found else {
                continue;
            };
            if binding.global {
                continue;
            }
            if self.funcs[child_idx]
                .upvalue_cache
                .get(binding.id)
                .is_some()
            {
                continue;
            }
            let slot = binding.wide_slot.unwrap_or(u16::from(binding.reg));
            match self.ensure_upvalue(child_idx, binding.owner, binding.id, slot) {
                Ok(index) => {
                    let desc = self.funcs[child_idx].upvalues[index as usize];
                    plan.pairs.push((binding.id, index));
                    plan.descs.push(desc);
                }
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        if let Some(mut stub) = self.funcs.pop() {
            self.buffers.take_back(&mut stub);
        }
        self.cur = parent;
        result?;
        let mut snapshot = self.capture_lazy_snapshot(parent, &refs);
        snapshot.shift(self.lazy_origin);
        let full_start = i64::from(span.start) + self.lazy_origin;
        let full_end = i64::from(span.end) + self.lazy_origin;
        if full_start < 0 || full_end < full_start || full_end > i64::from(u32::MAX) {
            return Err(PError::new(
                ErrorKind::InternalError,
                "lazy span out of range",
            ));
        }
        let context = LazyContext {
            is_module: bits.has(LazyBits::IS_MODULE),
            allow_super: bits.has(LazyBits::ALLOW_SUPER),
            allow_super_call: bits.has(LazyBits::ALLOW_SUPER_CALL),
            allow_new_target: bits.has(LazyBits::IN_FUNCTION),
            class_init: bits.has(LazyBits::CLASS_INIT),
            await_reserved: bits.has(LazyBits::AWAIT_RESERVED),
            yield_reserved: bits.has(LazyBits::YIELD_RESERVED),
            privates,
            compiler: Some(Arc::new(snapshot)),
            proposals: self.proposals,
        };
        let lazy_span = LazyFunctionSpan {
            source_start: full_start as u32,
            source_end: full_end as u32,
            flags: parse_flags,
            param_count,
            context,
            kind: func_kind,
        };
        let entry = LazyEntry {
            script: self.lazy_script,
            span: lazy_span,
            chunk_flags,
            name,
            length,
            param_count,
            plan: plan.clone(),
        };
        let lazy_id = self
            .lazy_store
            .as_mut()
            .ok_or_else(|| PError::new(ErrorKind::InternalError, "missing lazy store"))?
            .add_entry(entry);
        let body = ChunkBody {
            name,
            flags: ChunkFlags(chunk_flags),
            param_count,
            length,
            max_regs: 2,
            code: vec![
                encode_abx(Opcode::CompileLazy, 0, 0),
                lazy_id,
                encode_abx(Opcode::Return, 0, 0),
            ],
            upvalues: plan.descs,
            // `shift_chunk_spans` adds the offset of the outer function to these.
            source_span: span,
            text_span: span,
            ..ChunkBody::default()
        };
        verify_chunk(&body).map_err(|error| PError::new(error.kind, error.message))?;
        Ok(self.chunks.push(body))
    }
}

#[cfg(test)]
#[path = "lazy_store_tests.rs"]
mod tests;
