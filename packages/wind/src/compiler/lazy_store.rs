// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deferred function compilation: per-VM lazy entries, stub chunks, and compilation.

use std::sync::Arc;

use rustc_hash::FxHashSet;

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkArena, ChunkFlags, SourceText, UpvalueDesc, source_text_from_str, trim_list,
};
use crate::compiler::emit::Compiler;
use crate::compiler::lazy::{
    LazyCompilerSnapshot, find_function_id, method_params_offset, shift_chunk_spans, wrapper_offset,
};
use crate::error::{ErrorKind, JsError, Span};
use crate::heap::Heap;
use crate::parser::PError;
use crate::parser::ast::{FunctionKind, LazyBits};
use crate::parser::parse_script_rules;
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

/// Eval sources shorter than this compile eagerly. Deferred entries are not freed when a closure
/// is collected, so a page that calls eval with many small sources would keep each source text.
pub(crate) const MIN_LAZY_EVAL_SOURCE: usize = 4096;

/// Lazy compilation settings for an eval source that may defer its functions.
pub(crate) struct EvalLazy<'a> {
    pub(crate) store: &'a mut LazyStore,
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
    pub source: SourceText,
    pub len: usize,
    pub live: u32,
}

/// One deferred function: source span, parse context, snapshot, and upvalue plan.
#[derive(Clone, Debug)]
pub struct LazyEntry {
    pub script: u32,
    pub span: LazyFunctionSpan,
    pub chunk_flags: u16,
    pub name: Atom,
    pub inferred_name: Atom,
    pub length: u16,
    pub param_count: u16,
    pub plan: LazyPlan,
}

impl LazyEntry {
    fn bytes(&self) -> usize {
        std::mem::size_of::<LazyEntry>()
            + self.plan.pairs.capacity() * 6
            + self.plan.descs.capacity() * 4
            + self.span.context.privates.capacity() * 4
    }
    pub(crate) fn property_name(&self) -> Atom {
        if self.name.is_invalid() {
            self.inferred_name
        } else {
            self.name
        }
    }
    pub(crate) fn infer_name(&mut self, name: Atom) -> bool {
        let anonymous = self.property_name().is_invalid();
        if anonymous {
            self.inferred_name = name;
        }
        anonymous
    }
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
    pub fn add_script(&mut self, source: SourceText) -> u32 {
        let len = source.len();
        self.push_script(LazyScript {
            source,
            len,
            live: 0,
        })
    }

    fn push_script(&mut self, script: LazyScript) -> u32 {
        if let Some(index) = self.script_free.pop()
            && let Some(slot) = self.scripts.get_mut(index as usize)
        {
            *slot = Some(script);
            return index;
        }
        let index = self.scripts.len() as u32;
        self.scripts.push(Some(script));
        index
    }

    /// Reserves a script slot with its source length so deferral checks work before copying.
    /// The source text is filled by `set_script_source` only after the AST is dropped.
    pub fn reserve_script(&mut self, len: usize) -> u32 {
        self.push_script(LazyScript {
            source: source_text_from_str(""),
            len,
            live: 0,
        })
    }

    /// Fills a reserved script slot with its source text once compilation succeeds.
    /// Both `source` and `len` stay in sync for any deferred function compiled later.
    pub fn set_script_source(&mut self, script: u32, source: SourceText) {
        if let Some(Some(slot)) = self.scripts.get_mut(script as usize) {
            slot.len = source.len();
            slot.source = source;
        }
    }

    /// Releases an empty script slot after compilation.
    pub fn drop_empty_script(&mut self, script: u32) {
        if self
            .scripts
            .get(script as usize)
            .is_some_and(|slot| slot.as_ref().is_some_and(|s| s.live == 0))
        {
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
    pub(crate) fn undo_pending(&mut self) -> usize {
        let mut bytes = 0;
        for id in std::mem::take(&mut self.pending) {
            if let Some(entry) = self.take_entry(id) {
                bytes += entry.bytes();
                self.entry_free.push(id);
                self.dec_live(entry.script);
            }
        }
        bytes
    }
    pub(crate) fn live_bytes(&self) -> usize {
        self.entries.iter().flatten().map(|e| e.bytes()).sum()
    }
    fn dec_live(&mut self, script: u32) -> bool {
        let Some(Some(script)) = self.scripts.get_mut(script as usize) else {
            return false;
        };
        script.live = script.live.saturating_sub(1);
        script.live == 0
    }
    /// Starts a new compilation. The entries of the one before stay.
    pub(crate) fn begin(&mut self) {
        self.pending.clear();
    }
    pub fn add_entry(&mut self, entry: LazyEntry) -> u32 {
        self.created = self.created.wrapping_add(1);
        if let Some(Some(script)) = self.scripts.get_mut(entry.script as usize) {
            script.live = script.live.saturating_add(1);
        }
        let slot = Some(Box::new(entry));
        let id = if let Some(id) = self.entry_free.pop()
            && let Some(target) = self.entries.get_mut(id as usize)
        {
            *target = slot;
            id
        } else {
            let id = self.entries.len() as u32;
            self.entries.push(slot);
            id
        };
        self.pending.push(id);
        id
    }

    pub fn take_entry(&mut self, id: u32) -> Option<Box<LazyEntry>> {
        self.entries
            .get_mut(id as usize)
            .and_then(|slot| slot.take())
    }

    #[inline]
    pub(crate) fn entry(&self, id: u32) -> Option<&LazyEntry> {
        self.entries.get(id as usize)?.as_deref()
    }

    #[inline]
    pub(crate) fn entry_mut(&mut self, id: u32) -> Option<&mut LazyEntry> {
        self.entries.get_mut(id as usize)?.as_deref_mut()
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

    #[allow(dead_code)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        let ids =
            (self.entry_free.capacity() + self.script_free.capacity() + self.pending.capacity())
                * size_of::<u32>();
        self.entries.capacity() * size_of::<Option<Box<LazyEntry>>>()
            + self.scripts.capacity() * size_of::<Option<LazyScript>>()
            + ids
    }

    pub(crate) fn memory_parts(
        &self,
        text: &mut impl FnMut(&SourceText),
    ) -> crate::vm::memory::LazyStats {
        use crate::vm::memory::{LazyStats, list};
        let mut stats = LazyStats::default();
        let mut seen: FxHashSet<usize> = FxHashSet::default();
        stats.scripts_cap = self.scripts.capacity();
        stats.scripts_vec_b = list(&self.scripts);
        for script in self.scripts.iter().flatten() {
            text(&script.source);
            if script.live > 0 {
                stats.scripts_live += 1;
            }
        }
        stats.entries_cap = self.entries.capacity();
        stats.entries_vec_b = list(&self.entries);
        stats.meta_b = list(&self.entry_free) + list(&self.script_free) + list(&self.pending);
        for entry in self.entries.iter().flatten() {
            stats.entries_live += 1;
            stats.entries_box_b += size_of::<LazyEntry>();
            stats.plan_pairs_b += list(&entry.plan.pairs);
            stats.plan_descs_b += list(&entry.plan.descs);
            stats.privates_b += list(&entry.span.context.privates);
            if let Some(snapshot) = &entry.span.context.compiler
                && seen.insert(Arc::as_ptr(snapshot) as usize)
            {
                stats.snapshots_n += 1;
                stats.snapshots_b += exact_snapshot_bytes(snapshot);
            }
        }
        stats.total_bytes = stats.entries_vec_b
            + stats.entries_box_b
            + stats.plan_pairs_b
            + stats.plan_descs_b
            + stats.privates_b
            + stats.snapshots_b
            + stats.scripts_vec_b
            + stats.meta_b;
        stats
    }

    /// Restores a taken entry so a failed first call can retry.
    pub fn restore_entry(&mut self, id: u32, entry: Box<LazyEntry>) {
        if let Some(slot) = self.entries.get_mut(id as usize) {
            *slot = Some(entry);
        }
    }

    pub fn script_source(&self, script: u32) -> Option<SourceText> {
        let script = self.scripts.get(script as usize)?.as_ref()?;
        Some(Arc::clone(&script.source))
    }

    pub fn release_script(&mut self, script: u32) {
        if self.dec_live(script) {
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
            stats.entry_bytes += entry.bytes() as u64;
            if let Some(snapshot) = &entry.span.context.compiler
                && seen.insert(Arc::as_ptr(snapshot) as usize)
            {
                stats.snapshot_count += 1;
                stats.snapshot_bytes += snapshot_bytes(snapshot);
            }
        }
        stats
    }

    pub fn visit_atoms(&self, visit: &mut impl FnMut(Atom)) {
        for entry in self.entries.iter().flatten() {
            visit(entry.name);
            visit(entry.inferred_name);
            for &atom in &entry.span.context.privates {
                visit(atom);
            }
            if let Some(snapshot) = &entry.span.context.compiler {
                let frames = snapshot.parents.iter().flat_map(|parent| &parent.scopes);
                for binding in frames.flat_map(|frame| &frame.bindings) {
                    visit(binding.atom);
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

fn exact_snapshot_bytes(snapshot: &LazyCompilerSnapshot) -> usize {
    use crate::vm::memory::{list, table};
    let mut bytes = 2 * size_of::<usize>()
        + size_of::<LazyCompilerSnapshot>()
        + list(&snapshot.parents)
        + list(&snapshot.private_scopes)
        + table(snapshot.const_atoms.capacity(), size_of::<Atom>());
    for parent in &snapshot.parents {
        bytes += list(&parent.scopes)
            + list(&parent.dynamic_scopes)
            + list(&parent.eval.eval_vars)
            + table(
                parent.const_regs.capacity(),
                size_of::<(u8, crate::value::Value)>(),
            );
        for frame in &parent.scopes {
            bytes += list(&frame.bindings);
        }
    }
    for frame in &snapshot.private_scopes {
        bytes += list(frame);
    }
    bytes
}

fn snapshot_bytes(snapshot: &LazyCompilerSnapshot) -> u64 {
    let mut bytes = std::mem::size_of::<LazyCompilerSnapshot>();
    for parent in &snapshot.parents {
        bytes += std::mem::size_of::<crate::compiler::lazy::LazyParentSnapshot>();
        for frame in &parent.scopes {
            bytes += std::mem::size_of::<crate::compiler::scope::ScopeSnapshot>()
                + frame.bindings.capacity()
                    * std::mem::size_of::<crate::compiler::scope::Binding>();
        }
        bytes += parent.dynamic_scopes.capacity() * 16
            + parent.eval.eval_vars.capacity() * 4
            + parent.const_regs.capacity() * 16;
    }
    for frame in &snapshot.private_scopes {
        bytes += frame.capacity() * 8;
    }
    bytes += snapshot.private_scopes.capacity() * 24 + snapshot.const_atoms.capacity() * 4;
    bytes as u64
}

impl LazyCompilerSnapshot {
    pub(crate) fn shift(&mut self, delta: i64) {
        if delta == 0 {
            return;
        }
        for parent in &mut self.parents {
            for binding in parent
                .scopes
                .iter_mut()
                .flat_map(|frame| &mut frame.bindings)
            {
                let position = i64::from(binding.init_pos) + delta;
                binding.init_pos = position.clamp(0, i64::from(u32::MAX)) as u32;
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
    run: impl FnOnce(&mut crate::vm::Vm, &mut LazyStore) -> R,
) -> R {
    let mut store = std::mem::take(&mut vm.lazy_store);
    let result = run(vm, &mut store);
    vm.lazy_store = store;
    result
}

/// Parses and compiles a classic script from borrowed `&str` with the lazy store attached.
pub(crate) fn compile_script_source(
    vm: &mut crate::vm::Vm,
    source: &str,
) -> Result<ChunkId, JsError> {
    compile_script_with(vm, source, || source_text_from_str(source))
}

/// Parses and compiles a classic script from shared `SourceText` without copying its bytes.
/// Both `LazyStore` and `ChunkArena` retain clones of `source` on success.
pub(crate) fn compile_script_source_shared(
    vm: &mut crate::vm::Vm,
    source: &SourceText,
) -> Result<ChunkId, JsError> {
    compile_script_with(vm, source, || Arc::clone(source))
}

fn compile_script_with(
    vm: &mut crate::vm::Vm,
    source: &str,
    into_text: impl FnOnce() -> SourceText,
) -> Result<ChunkId, JsError> {
    let first = vm.chunks.mark();
    let preparse_min_bytes = if vm.lazy_policy.force {
        1
    } else {
        vm.lazy_policy.min_bytes
    };
    let program = crate::parser::parse_script_with_lazy(
        source,
        &mut vm.atoms,
        false,
        vm.proposals,
        preparse_min_bytes,
    )?;
    let _ast = crate::vm::memory::Held::ast(&program);
    let result = with_vm_store(vm, |vm, store| {
        store.proposals = vm.proposals;
        let script = store.reserve_script(source.len());
        let result = crate::compiler::compile_script_in_vm(
            &program,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            false,
            store,
            script,
        );
        vm.note_memory_with_store(store);
        drop(_ast);
        drop(program);
        if result.is_ok() {
            let text = into_text();
            store.set_script_source(script, Arc::clone(&text));
            vm.chunks.add_source(first, &text);
        } else {
            // Stubs that stay behind would later free entries that belong to other functions.
            // Those take over the numbers of the entries that go away here.
            vm.chunks.truncate(first);
            vm.chunks.body_bytes = vm.chunks.body_bytes.saturating_sub(store.undo_pending());
        }
        store.drop_empty_script(script);
        result
    });
    vm.note_memory();
    result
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
    let mut store = std::mem::take(&mut vm.lazy_store);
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
    drop(program);
    if result.is_ok() {
        vm.chunks.add_source(first, source);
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
    entry: &LazyEntry,
    source_all: &str,
    heap: &mut Heap,
    atoms: &mut crate::atom::AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, JsError> {
    compile_lazy_entry_keep_ast(store, entry, source_all, heap, atoms, chunks).map(|(id, _)| id)
}

#[optimize(size)]
fn compile_lazy_entry_keep_ast(
    store: &mut LazyStore,
    entry: &LazyEntry,
    source_all: &str,
    heap: &mut Heap,
    atoms: &mut crate::atom::AtomTable,
    chunks: &mut ChunkArena,
) -> Result<(ChunkId, crate::parser::ast::Program), JsError> {
    let _nesting = crate::nesting::start();
    store.begin();
    let span = &entry.span;
    let start = span.source_start as usize;
    let end = span.source_end as usize;
    let source = source_all
        .get(start..end)
        .ok_or_else(|| internal("lazy function span out of bounds"))?;
    let strict = span.flags & FLAG_STRICT != 0;
    let context = &span.context;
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
        skip_lazy_blocks: false,
        preparse_min_bytes: 0,
        in_direct_eval: false,
        in_indirect_eval: false,
    };
    let (parsed, delta) = match span.kind {
        FunctionKind::Method => {
            let params_off = method_params_offset(source)
                .filter(|&offset| offset > 0)
                .ok_or_else(|| internal("lazy method header has no parameter list"))?;
            // Pad the synthetic key so every wrapped span maps to the original source bytes.
            let key = "m".repeat(params_off);
            let wrapped = format!("({{{key}{}}})", &source[params_off..]);
            let delta = i64::from(span.source_start) - 2;
            let parsed = parse_script_rules(&wrapped, atoms, strict, rules)
                .map_err(|error| shift_error(error, delta))?;
            (parsed, delta)
        }
        _ => {
            let origin_offset = match span.kind {
                FunctionKind::Expression => 1,
                FunctionKind::Arrow | FunctionKind::Declaration => {
                    wrapper_offset(source, span.flags)
                }
                FunctionKind::Method => unreachable!(),
            };
            let delta = i64::from(span.source_start) - i64::from(origin_offset);
            let parsed = if origin_offset == 0 {
                parse_script_rules(source, atoms, strict, rules)
            } else {
                parse_script_rules(&format!("({source})"), atoms, strict, rules)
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
            compiler.lazy_script = entry.script;
            compiler.lazy_origin = delta;
            compiler.lazy_policy = policy;
            compiler.proposals = context.proposals;
            compiler.pending_lazy_plan = Some(Box::new(entry.plan.clone()));
            let parent = match &span.context.compiler {
                Some(snapshot) => {
                    compiler.restore_lazy_snapshot(snapshot.as_ref(), delta);
                    compiler.funcs.len().saturating_sub(1)
                }
                None => {
                    compiler.push_func(None, strict, false, Atom::INVALID);
                    0
                }
            };
            compiler.lazy_store = Some(std::mem::take(store));
            let extra_flags = entry.chunk_flags & ChunkFlags::METHOD;
            let result = compiler.compile_function_chunk(fn_id, parent, extra_flags);
            *store = compiler.lazy_store.take().unwrap_or_default();
            result
        },
    );
    let chunk_id = result.map_err(|error| shift_error(error.into_inner(), delta))?;
    if let Some(body) = chunks
        .get_mut(chunk_id)
        .and_then(|chunk| chunk.as_resident_mut())
    {
        body.name = entry.name;
        body.inferred_name = entry.inferred_name;
        body.length = entry.length;
        body.param_count = entry.param_count;
    }
    shift_chunk_spans(chunks, first_id, delta).map_err(PError::into_inner)?;
    if span.kind == FunctionKind::Method {
        chunks.set_text_span(chunk_id, Span::new(span.source_start, span.source_end));
    }
    Ok((chunk_id, parsed))
}

/// Compiles the deferred function behind `lazy_id` into its stub chunk slot in place. A frame
/// that runs the stub refers to code that is gone after that, so the caller has to renew it.
#[optimize(size)]
pub(crate) fn compile_lazy_at(
    vm: &mut crate::vm::Vm,
    lazy_id: u32,
    chunk_id: ChunkId,
) -> Result<(), JsError> {
    with_vm_store(vm, |vm, store| {
        let Some(entry) = store.take_entry(lazy_id) else {
            return Err(internal("invalid lazy function id"));
        };
        let Some(source) = store.script_source(entry.script) else {
            store.restore_entry(lazy_id, entry);
            return Err(internal("missing lazy script source"));
        };
        let _src = crate::vm::memory::Held::source_text(&source);
        let url = vm
            .chunks
            .get(chunk_id)
            .and_then(|chunk| chunk.source_url.clone());
        let first_new = vm.chunks.mark();
        let outcome = match compile_lazy_entry_keep_ast(
            store,
            entry.as_ref(),
            &source,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
        ) {
            Ok((root, parsed)) => {
                let _ast = crate::vm::memory::Held::ast(&parsed);
                vm.note_memory_with_store(store);
                drop(_ast);
                drop(parsed);
                if vm.chunks.replace_lazy_chunk(chunk_id, root) {
                    Ok(())
                } else {
                    Err(internal("lazy chunk replacement failed"))
                }
            }
            Err(error) => Err(error),
        };
        if let Err(error) = outcome {
            // A page can call a function that does not compile again and again.
            vm.chunks.body_bytes = vm.chunks.body_bytes.saturating_sub(store.undo_pending());
            vm.chunks.truncate(first_new);
            store.restore_entry(lazy_id, entry);
            return Err(error);
        }
        vm.lazy_compiled = vm.lazy_compiled.wrapping_add(1);
        vm.lazy_compiled_bytes = vm
            .lazy_compiled_bytes
            .wrapping_add(slice_len(entry.as_ref()));
        if let Some(url) = url {
            vm.chunks.set_source_url(first_new, url);
        }
        vm.chunks.set_source_text(first_new, &source);
        vm.chunks.body_bytes = vm.chunks.body_bytes.saturating_sub(entry.bytes());
        store.free_entry(lazy_id);
        store.release_script(entry.script);
        vm.note_memory_with_store(store);
        Ok(())
    })
}

/// Compiles every still-deferred function without running it; test and measurement helper.
pub fn compile_all_lazy(vm: &mut crate::vm::Vm) -> Result<(usize, u64), JsError> {
    with_vm_store(vm, |vm, store| {
        let mut compiled = 0usize;
        let mut slice_bytes = 0u64;
        let mut cursor = 0usize;
        while let Some((lazy_id, entry)) =
            store
                .entries
                .iter()
                .enumerate()
                .skip(cursor)
                .find_map(|(index, slot)| {
                    let entry = slot.as_ref()?;
                    Some((index as u32, (**entry).clone()))
                })
        {
            cursor = lazy_id as usize + 1;
            let Some(source) = store.script_source(entry.script) else {
                return Err(internal("missing lazy script source"));
            };
            slice_bytes += slice_len(&entry);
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

fn slice_len(entry: &LazyEntry) -> u64 {
    u64::from(
        entry
            .span
            .source_end
            .saturating_sub(entry.span.source_start),
    )
}

fn lazy_span_flags(func: &crate::parser::ast::FunctionAst, strict: bool) -> u16 {
    (if strict { FLAG_STRICT } else { 0 })
        | (if func.is_arrow { FLAG_ARROW } else { 0 })
        | (if func.is_generator { FLAG_GENERATOR } else { 0 })
        | (if func.is_async { FLAG_ASYNC } else { 0 })
}

impl<'a> Compiler<'a> {
    pub(crate) fn lazy_eligible(&self, fn_id: crate::parser::ast::FnId, extra_flags: u16) -> bool {
        let Some(store) = self.lazy_store.as_ref() else {
            return false;
        };
        let func = &self.arena.functions[fn_id.0 as usize];
        let bits = func.lazy;
        if !bits.has(LazyBits::ALLOWED)
            || bits.has(LazyBits::DYNAMIC)
            || func.is_generator
            || func.is_async
            || (extra_flags & !ChunkFlags::METHOD) != 0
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
        policy.force || bits.has(LazyBits::PREPARSED) || full_end - full_start >= policy.min_bytes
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
        let result = if self.lazy_eligible(fn_id, extra_flags) {
            self.compile_lazy_child_function(fn_id, parent, extra_flags)
        } else {
            self.compile_function_chunk(fn_id, parent, extra_flags)
        };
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
        self.make_lazy_stub(fn_id, parent, extra_flags)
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
        let no_refs = bits.has(LazyBits::NO_REFS);
        let refs = self.lazy_stub_refs(func.free_refs, parent, is_arrow, no_refs);
        let func_kind = func.kind;
        let parse_flags = lazy_span_flags(func, strict);
        let (full_start, full_end) = shifted_bounds(span, self.lazy_origin)
            .ok_or_else(|| internal("lazy span out of range"))?;
        let length = self.function_length(params) as u16;
        let param_count =
            u16::try_from(params.len).map_err(|_| internal("too many function parameters"))?;
        let chunk_flags = extra_flags | (parse_flags & (FLAG_STRICT | FLAG_ARROW));
        let mut plan = LazyPlan::default();
        for &atom in refs.as_ref() {
            if atom == Atom::INVALID {
                continue;
            }
            let Some(binding) = self.lookup_binding_from(parent, atom) else {
                continue;
            };
            if binding.global || plan.pairs.iter().any(|&(id, _)| id == binding.id) {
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
            if plan.descs.len() >= u16::MAX as usize {
                return Err(internal("upvalue table overflow").into());
            }
            let index = plan.descs.len() as u16;
            plan.pairs.push((binding.id, index));
            plan.descs.push(desc);
        }
        let compiler_snapshot =
            self.lazy_stub_snapshot(parent, &refs, is_arrow, no_refs, plan.pairs.is_empty());
        drop(refs);
        let Some(store) = self.lazy_store.as_mut() else {
            return Err(internal("missing lazy store").into());
        };
        let privates: Vec<Atom> = self
            .private_scopes
            .iter()
            .flatten()
            .map(|&(raw, _)| raw)
            .collect();
        let context = LazyContext {
            is_module: bits.has(LazyBits::IS_MODULE),
            allow_super: bits.has(LazyBits::ALLOW_SUPER),
            allow_super_call: bits.has(LazyBits::ALLOW_SUPER_CALL),
            allow_new_target: bits.has(LazyBits::IN_FUNCTION),
            class_init: bits.has(LazyBits::CLASS_INIT),
            await_reserved: bits.has(LazyBits::AWAIT_RESERVED),
            yield_reserved: bits.has(LazyBits::YIELD_RESERVED),
            privates,
            compiler: compiler_snapshot,
            proposals: self.proposals,
        };
        let lazy_span = LazyFunctionSpan {
            source_start: full_start,
            source_end: full_end,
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
            inferred_name: Atom::INVALID,
            length,
            param_count,
            plan,
        };
        let bytes = entry.bytes();
        let lazy_id = store.add_entry(entry);
        let id = self.chunks.push_lazy_with_text(lazy_id, span);
        self.chunks.body_bytes += bytes;
        Ok(id)
    }
}

#[cfg(test)]
#[path = "lazy_store_tests.rs"]
mod tests;
