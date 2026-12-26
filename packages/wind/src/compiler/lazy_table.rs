// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flat lazy-entry table with pooled upvalue plans and deduplicated private names.

use std::sync::Arc;

use rustc_hash::FxHashSet;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkFlags, SourceText, UpvalueDesc, source_text_from_str, trim_list};
use crate::compiler::lazy::{LazyCompilerSnapshot, LazyParentSnapshot};
use crate::compiler::scope::{Binding, ScopeSnapshot};
use crate::parser::ast::FunctionKind;

pub const FLAG_STRICT: u16 = ChunkFlags::STRICT;
pub const FLAG_ARROW: u16 = ChunkFlags::ARROW;
pub const FLAG_GENERATOR: u16 = ChunkFlags::GENERATOR;
pub const FLAG_ASYNC: u16 = ChunkFlags::ASYNC;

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

pub(crate) const VACANT_SCRIPT: u32 = u32::MAX;

pub(crate) const CTX_IS_MODULE: u16 = 1 << 0;
pub(crate) const CTX_ALLOW_SUPER: u16 = 1 << 1;
pub(crate) const CTX_ALLOW_SUPER_CALL: u16 = 1 << 2;
pub(crate) const CTX_ALLOW_NEW_TARGET: u16 = 1 << 3;
pub(crate) const CTX_CLASS_INIT: u16 = 1 << 4;
pub(crate) const CTX_AWAIT_RESERVED: u16 = 1 << 5;
pub(crate) const CTX_YIELD_RESERVED: u16 = 1 << 6;
pub(crate) const CTX_PROPOSALS: u16 = 1 << 7;
pub(crate) const CTX_PATCH_FIELDS: u16 = 1 << 12;

pub(crate) fn kind_code(kind: FunctionKind) -> u16 {
    match kind {
        FunctionKind::Declaration => 0,
        FunctionKind::Expression => 1,
        FunctionKind::Arrow => 2,
        FunctionKind::Method => 3,
    }
}

/// One deferred function: source span, parse context, snapshot, and upvalue plan.
#[derive(Clone, Debug)]
pub struct LazyEntry {
    pub script: u32,
    pub source_start: u32,
    pub source_end: u32,
    pub name: Atom,
    pub inferred_name: Atom,
    pub compiler: Option<Arc<LazyCompilerSnapshot>>,
    pub plan_start: u32,
    pub chunk_flags: u16,
    pub ctx_bits: u16,
    pub length: u16,
    pub param_count: u16,
    pub plan_len: u16,
    pub priv_idx: u16,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<LazyEntry>() == 40);

impl LazyEntry {
    pub(crate) fn vacant() -> Self {
        Self {
            script: VACANT_SCRIPT,
            source_start: 0,
            source_end: 0,
            name: Atom::INVALID,
            inferred_name: Atom::INVALID,
            compiler: None,
            plan_start: 0,
            chunk_flags: 0,
            ctx_bits: 0,
            length: 0,
            param_count: 0,
            plan_len: 0,
            priv_idx: 0,
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.script != VACANT_SCRIPT
    }

    pub(crate) fn kind(&self) -> FunctionKind {
        match (self.ctx_bits >> 8) & 0b11 {
            0 => FunctionKind::Declaration,
            1 => FunctionKind::Expression,
            2 => FunctionKind::Arrow,
            _ => FunctionKind::Method,
        }
    }

    pub(crate) fn parse_flags(&self) -> u16 {
        (self.chunk_flags & (FLAG_STRICT | FLAG_ARROW)) | (((self.ctx_bits >> 10) & 0b11) << 2)
    }

    pub(crate) fn ctx_flag(&self, bit: u16) -> bool {
        self.ctx_bits & bit != 0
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

    pub(crate) fn bytes(&self) -> usize {
        core::mem::size_of::<LazyEntry>() + usize::from(self.plan_len) * 8
    }
}

/// All deferred functions and retained script sources for one VM.
#[derive(Clone, Debug, Default)]
pub struct LazyStore {
    pub scripts: Vec<Option<LazyScript>>,
    pub entries: Vec<LazyEntry>,
    plan_descs: Vec<UpvalueDesc>,
    plan_binding_ids: Vec<u32>,
    privates: Vec<Box<[Atom]>>,
    pub policy: LazyPolicy,
    pub created: u64,
    pub proposals: bool,
    script_free: Vec<u32>,
    entry_free: Vec<u32>,
    pending: Vec<u32>,
    pending_plan_mark: usize,
    live_count: u32,
    live_plan_items: usize,
    privates_bytes: usize,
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

fn reserve_quarter<T>(list: &mut Vec<T>, extra: usize) {
    if list.len() + extra > list.capacity() && list.len() >= 1024 {
        list.reserve_exact((list.len() >> 2).max(extra).max(256));
    }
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

    /// Starts a new compilation. The entries of the one before stay.
    pub(crate) fn begin(&mut self) {
        self.pending.clear();
        self.pending_plan_mark = self.plan_descs.len();
    }

    pub(crate) fn push_plan(&mut self, binding_ids: &[u32], descs: &[UpvalueDesc]) -> (u32, u16) {
        if descs.is_empty() {
            return (0, 0);
        }
        reserve_quarter(&mut self.plan_descs, descs.len());
        reserve_quarter(&mut self.plan_binding_ids, binding_ids.len());
        let start = self.plan_descs.len() as u32;
        self.plan_descs.extend_from_slice(descs);
        self.plan_binding_ids.extend_from_slice(binding_ids);
        self.live_plan_items += descs.len();
        (start, descs.len() as u16)
    }

    pub(crate) fn push_privates(&mut self, privates: &[Atom]) -> u16 {
        if privates.is_empty() {
            return 0;
        }
        if self.privates.last().is_some_and(|last| &**last == privates) {
            return self.privates.len() as u16;
        }
        if self.privates.len() >= u16::MAX as usize {
            if let Some(pos) = self.privates.iter().position(|p| &**p == privates) {
                return (pos + 1) as u16;
            }
            return u16::MAX;
        }
        self.privates.push(Box::<[Atom]>::from(privates));
        self.privates_bytes += core::mem::size_of_val(privates);
        self.privates.len() as u16
    }

    pub fn plan_descs(&self, id: u32) -> &[UpvalueDesc] {
        self.entry(id)
            .map_or(&[], |entry| self.plan_descs_of(entry))
    }

    pub(crate) fn plan_descs_of(&self, entry: &LazyEntry) -> &[UpvalueDesc] {
        if entry.plan_len == 0 {
            return &[];
        }
        let start = entry.plan_start as usize;
        let end = start + usize::from(entry.plan_len);
        self.plan_descs.get(start..end).unwrap_or(&[])
    }

    pub(crate) fn plan_for(&self, entry: &LazyEntry) -> LazyPlan {
        if entry.plan_len == 0 {
            return LazyPlan::default();
        }
        let start = entry.plan_start as usize;
        let end = start + usize::from(entry.plan_len);
        let ids = self.plan_binding_ids.get(start..end).unwrap_or(&[]);
        LazyPlan {
            pairs: ids
                .iter()
                .enumerate()
                .map(|(index, &id)| (id, index as u16))
                .collect(),
            descs: self.plan_descs_of(entry).to_vec(),
        }
    }

    pub(crate) fn privates_of(&self, entry: &LazyEntry) -> &[Atom] {
        if entry.priv_idx == 0 {
            return &[];
        }
        self.privates
            .get(entry.priv_idx as usize - 1)
            .map_or(&[], |privates| privates.as_ref())
    }

    pub(crate) fn add_entry(&mut self, entry: LazyEntry) -> u32 {
        self.created = self.created.wrapping_add(1);
        if let Some(Some(script)) = self.scripts.get_mut(entry.script as usize) {
            script.live = script.live.saturating_add(1);
        }
        self.live_count = self.live_count.saturating_add(1);
        let id = if let Some(id) = self.entry_free.pop()
            && let Some(slot) = self.entries.get_mut(id as usize)
        {
            *slot = entry;
            id
        } else {
            reserve_quarter(&mut self.entries, 1);
            let id = self.entries.len() as u32;
            self.entries.push(entry);
            id
        };
        self.pending.push(id);
        id
    }

    pub(crate) fn take_entry(&mut self, id: u32) -> Option<LazyEntry> {
        let slot = self.entries.get_mut(id as usize)?;
        if !slot.is_live() {
            return None;
        }
        let entry = core::mem::replace(slot, LazyEntry::vacant());
        self.live_count = self.live_count.saturating_sub(1);
        self.live_plan_items = self
            .live_plan_items
            .saturating_sub(usize::from(entry.plan_len));
        Some(entry)
    }

    pub(crate) fn restore_entry(&mut self, id: u32, entry: LazyEntry) {
        let plan_len = usize::from(entry.plan_len);
        if let Some(slot) = self.entries.get_mut(id as usize) {
            *slot = entry;
            self.live_count = self.live_count.saturating_add(1);
            self.live_plan_items = self.live_plan_items.saturating_add(plan_len);
        }
    }

    /// Returns `id` to the free list after its stub has been replaced.
    pub fn free_entry(&mut self, id: u32) {
        if self
            .entries
            .get(id as usize)
            .is_some_and(|entry| !entry.is_live())
        {
            self.entry_free.push(id);
        }
    }

    #[inline]
    pub(crate) fn entry(&self, id: u32) -> Option<&LazyEntry> {
        self.entries
            .get(id as usize)
            .filter(|entry| entry.is_live())
    }

    #[inline]
    pub(crate) fn entry_mut(&mut self, id: u32) -> Option<&mut LazyEntry> {
        self.entries
            .get_mut(id as usize)
            .filter(|entry| entry.is_live())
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
        self.plan_descs.truncate(self.pending_plan_mark);
        self.plan_binding_ids.truncate(self.pending_plan_mark);
        bytes
    }

    pub(crate) fn live_bytes(&self) -> usize {
        self.live_count as usize * core::mem::size_of::<LazyEntry>()
            + self.live_plan_items * 8
            + self.privates_bytes
    }

    fn dec_live(&mut self, script: u32) -> bool {
        let Some(Some(script)) = self.scripts.get_mut(script as usize) else {
            return false;
        };
        script.live = script.live.saturating_sub(1);
        script.live == 0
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
        self.pending.clear();
        if self.live_count == 0 {
            self.entries.clear();
            self.entry_free.clear();
            self.plan_descs.clear();
            self.plan_binding_ids.clear();
            self.privates.clear();
            self.live_plan_items = 0;
            self.privates_bytes = 0;
            trim_list(&mut self.entries);
            trim_list(&mut self.entry_free);
            trim_list(&mut self.plan_descs);
            trim_list(&mut self.plan_binding_ids);
            trim_list(&mut self.privates);
            cut_scripts(&mut self.scripts, &mut self.script_free);
            return;
        }
        let len = self
            .entries
            .iter()
            .rposition(LazyEntry::is_live)
            .map_or(0, |at| at + 1);
        if len < self.entries.len() {
            self.entries.truncate(len);
        }
        self.entry_free
            .retain(|&id| (id as usize) < self.entries.len());
        trim_list(&mut self.entries);
        trim_list(&mut self.entry_free);
        cut_scripts(&mut self.scripts, &mut self.script_free);
        if self.plan_descs.len() > 1024 && self.live_plan_items * 2 < self.plan_descs.len() {
            self.compact_plans();
        }
    }

    fn compact_plans(&mut self) {
        let old_descs = std::mem::take(&mut self.plan_descs);
        let old_ids = std::mem::take(&mut self.plan_binding_ids);
        let mut descs = Vec::with_capacity(self.live_plan_items);
        let mut ids = Vec::with_capacity(self.live_plan_items);
        for entry in &mut self.entries {
            if !entry.is_live() {
                continue;
            }
            if entry.plan_len == 0 {
                entry.plan_start = 0;
                continue;
            }
            let start = entry.plan_start as usize;
            let end = start + usize::from(entry.plan_len);
            entry.plan_start = descs.len() as u32;
            descs.extend_from_slice(&old_descs[start..end]);
            ids.extend_from_slice(&old_ids[start..end]);
        }
        self.plan_descs = descs;
        self.plan_binding_ids = ids;
    }

    #[cfg(all(test, not(feature = "gc_zeal")))]
    pub(crate) fn capacity_bytes(&self) -> usize {
        let ids =
            (self.entry_free.capacity() + self.script_free.capacity() + self.pending.capacity())
                * core::mem::size_of::<u32>();
        self.entries.capacity() * core::mem::size_of::<LazyEntry>()
            + self.plan_descs.capacity() * core::mem::size_of::<UpvalueDesc>()
            + self.plan_binding_ids.capacity() * core::mem::size_of::<u32>()
            + self.privates.capacity() * core::mem::size_of::<Box<[Atom]>>()
            + self.privates_bytes
            + self.scripts.capacity() * core::mem::size_of::<Option<LazyScript>>()
            + ids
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
        let mut seen_snaps: FxHashSet<usize> = FxHashSet::default();
        let mut seen_parents: FxHashSet<usize> = FxHashSet::default();
        let mut seen_scopes: FxHashSet<usize> = FxHashSet::default();
        for script in self.scripts.iter().flatten() {
            if script.live > 0 {
                stats.script_bytes += script.source.len() as u64;
            }
        }
        stats.entry_bytes = self.live_bytes() as u64;
        for entry in self.entries.iter().filter(|entry| entry.is_live()) {
            stats.live_entries += 1;
            if let Some(snapshot) = &entry.compiler
                && seen_snaps.insert(Arc::as_ptr(snapshot) as usize)
            {
                stats.snapshot_count += 1;
                stats.snapshot_bytes +=
                    snapshot_bytes(snapshot, &mut seen_parents, &mut seen_scopes);
            }
        }
        stats
    }

    pub fn visit_atoms(&self, visit: &mut impl FnMut(Atom)) {
        for privates in &self.privates {
            for &atom in privates.iter() {
                visit(atom);
            }
        }
        let mut seen_snaps: FxHashSet<usize> = FxHashSet::default();
        let mut seen_parents: FxHashSet<usize> = FxHashSet::default();
        let mut seen_scopes: FxHashSet<usize> = FxHashSet::default();
        for entry in self.entries.iter().filter(|entry| entry.is_live()) {
            visit(entry.name);
            visit(entry.inferred_name);
            let Some(snapshot) = &entry.compiler else {
                continue;
            };
            if !seen_snaps.insert(Arc::as_ptr(snapshot) as usize) {
                continue;
            }
            for parent in &snapshot.parents {
                visit_parent_atoms(parent, &mut seen_parents, &mut seen_scopes, visit);
            }
            for frame in &snapshot.private_scopes {
                for &(raw, hidden) in frame {
                    visit(raw);
                    visit(hidden);
                }
            }
        }
    }
}

fn visit_parent_atoms(
    parent: &Arc<LazyParentSnapshot>,
    seen_parents: &mut FxHashSet<usize>,
    seen_scopes: &mut FxHashSet<usize>,
    visit: &mut impl FnMut(Atom),
) {
    if !seen_parents.insert(Arc::as_ptr(parent) as usize) {
        return;
    }
    for scope in &parent.scopes {
        visit_scope_atoms(scope, seen_scopes, visit);
    }
}

fn visit_scope_atoms(
    scope: &Arc<ScopeSnapshot>,
    seen_scopes: &mut FxHashSet<usize>,
    visit: &mut impl FnMut(Atom),
) {
    if !seen_scopes.insert(Arc::as_ptr(scope) as usize) {
        return;
    }
    for binding in &scope.bindings {
        visit(binding.atom);
    }
}

fn cut_scripts(scripts: &mut Vec<Option<LazyScript>>, free: &mut Vec<u32>) {
    let len = scripts
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |at| at + 1);
    if len < scripts.len() {
        scripts.truncate(len);
    }
    free.retain(|&id| (id as usize) < len);
    trim_list(scripts);
    trim_list(free);
}

fn snapshot_bytes(
    snapshot: &LazyCompilerSnapshot,
    seen_parents: &mut FxHashSet<usize>,
    seen_scopes: &mut FxHashSet<usize>,
) -> u64 {
    let mut bytes = core::mem::size_of::<LazyCompilerSnapshot>()
        + snapshot.parents.capacity() * core::mem::size_of::<Arc<LazyParentSnapshot>>();
    for parent in &snapshot.parents {
        if !seen_parents.insert(Arc::as_ptr(parent) as usize) {
            continue;
        }
        bytes += core::mem::size_of::<LazyParentSnapshot>()
            + parent.scopes.capacity() * core::mem::size_of::<Arc<ScopeSnapshot>>();
        for frame in &parent.scopes {
            if !seen_scopes.insert(Arc::as_ptr(frame) as usize) {
                continue;
            }
            bytes += core::mem::size_of::<ScopeSnapshot>()
                + frame.bindings.len() * core::mem::size_of::<Binding>()
                + frame.index.as_ref().map_or(0, |m| m.capacity() * 12);
        }
        bytes += parent.dynamic_scopes.capacity() * 16
            + parent.eval.eval_vars.capacity() * 4
            + parent.const_regs.capacity() * 16;
    }
    for frame in &snapshot.private_scopes {
        bytes += frame.capacity() * 8;
    }
    bytes += snapshot.private_scopes.capacity() * 24;
    bytes as u64
}
