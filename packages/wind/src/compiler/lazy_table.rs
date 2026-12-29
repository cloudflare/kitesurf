// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flat lazy-entry table with pooled upvalue plans and deduplicated private names.

use alloc::sync::Arc;
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::small_map::{SmallMap, SmallSet};

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::compiler::bytecode::{
    ChunkArena, ChunkFlags, ChunkMark, ChunkStorage, SourceText, UpvalueDesc, source_text_from_str,
    trim_list,
};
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
    pub url: Option<Arc<str>>,
    pub len: usize,
    pub live: u32,
    pub(crate) chunk_source: u32,
}
pub(crate) const VACANT_SCRIPT: u16 = u16::MAX;
pub(crate) const OVERFLOW_SCRIPT: u16 = u16::MAX - 1;
pub(crate) const OVERFLOW_SNAP: u16 = u16::MAX;
pub(crate) const OVERFLOW_LEN: u16 = 0x3F;
pub(crate) const OVERFLOW_PLAN_LEN: u16 = 0x3F;
const LAZY_FLAG_METHOD: u32 = 1 << 6;
pub(crate) const CTX_IS_MODULE: u32 = 1 << 7;
pub(crate) const CTX_ALLOW_SUPER: u32 = 1 << 8;
pub(crate) const CTX_ALLOW_SUPER_CALL: u32 = 1 << 9;
pub(crate) const CTX_ALLOW_NEW_TARGET: u32 = 1 << 10;
pub(crate) const CTX_CLASS_INIT: u32 = 1 << 11;
pub(crate) const CTX_AWAIT_RESERVED: u32 = 1 << 12;
pub(crate) const CTX_YIELD_RESERVED: u32 = 1 << 13;
pub(crate) const CTX_PROPOSALS: u32 = 1 << 14;
const KIND_SHIFT: u32 = 15;
pub(crate) const CTX_PATCH_FIELDS: u32 = 1 << 17;
const CTX_NAME_INFERRED: u32 = 1 << 18;
pub(crate) const CTX_HAS_OVERFLOW: u32 = 1 << 19;
const LEN_SHIFT: u32 = 20;
const PLAN_LEN_SHIFT: u32 = 26;
pub(crate) fn kind_code(kind: FunctionKind) -> u32 {
    match kind {
        FunctionKind::Declaration => 0,
        FunctionKind::Expression => 1,
        FunctionKind::Arrow => 2,
        FunctionKind::Method => 3,
    }
}
/// One deferred function: source span, packed flags, snapshot id, and upvalue plan.
/// Large scripts, lengths, plans, or snapshots spill into `LazyStore::overflow`.
#[derive(Clone, Copy, Debug)]
pub struct LazyEntry {
    pub source_start: u32,
    pub source_end: u32,
    name_atom: Atom,
    plan_start: u32,
    flags_ctx: u32,
    pub(super) script: u16,
    pub(super) snap_id: u16,
}
const _: () = assert!(core::mem::size_of::<LazyEntry>() == 24);
impl LazyEntry {
    pub(crate) fn vacant() -> Self {
        Self {
            source_start: 0,
            source_end: 0,
            name_atom: Atom::INVALID,
            plan_start: 0,
            flags_ctx: 0,
            script: VACANT_SCRIPT,
            snap_id: 0,
        }
    }
    pub(crate) fn is_live(&self) -> bool {
        self.script != VACANT_SCRIPT
    }
    pub(crate) fn kind(&self) -> FunctionKind {
        match (self.flags_ctx >> KIND_SHIFT) & 0b11 {
            0 => FunctionKind::Declaration,
            1 => FunctionKind::Expression,
            2 => FunctionKind::Arrow,
            _ => FunctionKind::Method,
        }
    }
    pub(crate) fn chunk_flags(&self) -> u16 {
        ((self.flags_ctx & 0x3F) as u16)
            | if self.flags_ctx & LAZY_FLAG_METHOD != 0 {
                ChunkFlags::METHOD
            } else {
                0
            }
    }
    pub(crate) fn parse_flags(&self) -> u16 {
        (self.flags_ctx & 0x0F) as u16
    }
    pub(crate) fn ctx_flag(&self, bit: u32) -> bool {
        self.flags_ctx & bit != 0
    }
    pub(crate) fn name(&self) -> Atom {
        if self.ctx_flag(CTX_NAME_INFERRED) {
            Atom::INVALID
        } else {
            self.name_atom
        }
    }
    pub(crate) fn inferred_name(&self) -> Atom {
        if self.ctx_flag(CTX_NAME_INFERRED) {
            self.name_atom
        } else {
            Atom::INVALID
        }
    }
    pub(crate) fn property_name(&self) -> Atom {
        self.name_atom
    }
    pub(crate) fn set_name(&mut self, atom: Atom) {
        self.name_atom = atom;
        self.flags_ctx &= !CTX_NAME_INFERRED;
    }
    pub(crate) fn set_inferred_name(&mut self, atom: Atom) {
        self.name_atom = atom;
        self.flags_ctx |= CTX_NAME_INFERRED;
    }
    pub(crate) fn infer_name(&mut self, name: Atom) -> bool {
        if self.name_atom.is_invalid() {
            self.set_inferred_name(name);
            true
        } else {
            false
        }
    }
    pub(crate) fn inline_length(&self) -> u16 {
        ((self.flags_ctx >> LEN_SHIFT) & 0x3F) as u16
    }
    pub(crate) fn inline_plan_len(&self) -> u16 {
        (self.flags_ctx >> PLAN_LEN_SHIFT) as u16
    }
    pub(crate) fn pack_flags_ctx(
        chunk_flags: u16,
        ctx_bits: u32,
        has_overflow: bool,
        inline_len: u16,
        inline_plan_len: u16,
    ) -> u32 {
        debug_assert_eq!(
            chunk_flags
                & !(ChunkFlags::STRICT
                    | ChunkFlags::ARROW
                    | ChunkFlags::GENERATOR
                    | ChunkFlags::ASYNC
                    | ChunkFlags::CONSTRUCTOR
                    | ChunkFlags::DERIVED_CTOR
                    | ChunkFlags::METHOD),
            0
        );
        let low = u32::from(chunk_flags & 0x3F);
        let method = if chunk_flags & ChunkFlags::METHOD != 0 {
            LAZY_FLAG_METHOD
        } else {
            0
        };
        let ov = if has_overflow { CTX_HAS_OVERFLOW } else { 0 };
        low | method
            | ctx_bits
            | ov
            | (u32::from(inline_len) << LEN_SHIFT)
            | (u32::from(inline_plan_len) << PLAN_LEN_SHIFT)
    }
}
#[derive(Clone, Debug)]
pub(super) struct LazySnapshotSlot {
    pub(super) snapshot: Arc<LazyCompilerSnapshot>,
    pub(super) live: u32,
}
#[derive(Clone, Debug, Default)]
pub(crate) struct LazyOverflow {
    pub(crate) script: u32,
    pub(crate) length: u16,
    pub(crate) plan_len: u16,
    pub(crate) priv_idx: u16,
    pub(crate) compiler: Option<Arc<LazyCompilerSnapshot>>,
}
pub(crate) struct NewLazyEntry {
    pub(crate) script: u32,
    pub(crate) source_start: u32,
    pub(crate) source_end: u32,
    pub(crate) name: Atom,
    pub(crate) compiler: Option<Arc<LazyCompilerSnapshot>>,
    pub(crate) plan_start: u32,
    pub(crate) plan_len: u16,
    pub(crate) chunk_flags: u16,
    pub(crate) ctx_bits: u32,
    pub(crate) length: u16,
    pub(crate) priv_idx: u16,
}
#[derive(Clone, Debug)]
pub(crate) struct TakenLazyEntry {
    pub(crate) entry: LazyEntry,
    pub(crate) overflow: Option<LazyOverflow>,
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
    pub(super) snapshots: Vec<Option<LazySnapshotSlot>>,
    pub(super) snapshot_free: Vec<u16>,
    pub(super) last_snapshot: u16,
    pub(super) overflow: SmallMap<u32, LazyOverflow>,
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
fn too_many_private_scopes() -> JsError {
    JsError::new(ErrorKind::InternalError, "too many private scopes")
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
            url: None,
            len,
            live: 0,
            chunk_source: 0,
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
        let source = source_text_from_str("");
        self.push_script(LazyScript {
            source,
            url: None,
            len,
            live: 0,
            chunk_source: 0,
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
    pub(crate) fn push_privates(&mut self, privates: &[Atom]) -> Result<u16, JsError> {
        if privates.is_empty() {
            return Ok(0);
        }
        if self.privates.last().is_some_and(|last| &**last == privates) {
            return u16::try_from(self.privates.len()).map_err(|_| too_many_private_scopes());
        }
        if self.privates.len() >= usize::from(u16::MAX) {
            if let Some(pos) = self.privates.iter().position(|p| &**p == privates) {
                return u16::try_from(pos + 1).map_err(|_| too_many_private_scopes());
            }
            return Err(too_many_private_scopes());
        }
        self.privates.push(Box::<[Atom]>::from(privates));
        self.privates_bytes += core::mem::size_of_val(privates);
        u16::try_from(self.privates.len()).map_err(|_| too_many_private_scopes())
    }
    pub fn plan_descs(&self, id: u32) -> &[UpvalueDesc] {
        let Some(entry) = self.entry(id) else {
            return &[];
        };
        self.plan_descs_with(id, entry)
    }
    fn plan_descs_with(&self, id: u32, entry: &LazyEntry) -> &[UpvalueDesc] {
        let plan_len = self.plan_len_of(id, entry);
        if plan_len == 0 {
            return &[];
        }
        let start = entry.plan_start as usize;
        let end = start + usize::from(plan_len);
        self.plan_descs.get(start..end).unwrap_or(&[])
    }
    pub(crate) fn plan_for_taken(&self, taken: &TakenLazyEntry) -> LazyPlan {
        let plan_len = taken.plan_len();
        if plan_len == 0 {
            return LazyPlan::default();
        }
        let start = taken.entry.plan_start as usize;
        let end = start + usize::from(plan_len);
        let ids = self.plan_binding_ids.get(start..end).unwrap_or(&[]);
        LazyPlan {
            pairs: ids
                .iter()
                .enumerate()
                .map(|(index, &id)| (id, index as u16))
                .collect(),
            descs: self.plan_descs.get(start..end).unwrap_or(&[]).to_vec(),
        }
    }
    pub(crate) fn privates_of_taken(&self, taken: &TakenLazyEntry) -> &[Atom] {
        let priv_idx = taken.priv_idx();
        if priv_idx == 0 {
            return &[];
        }
        self.privates
            .get(priv_idx as usize - 1)
            .map_or(&[], |privates| privates.as_ref())
    }
    pub(crate) fn overflow_clone(&self, id: u32) -> Option<LazyOverflow> {
        self.overflow.get(&id).cloned()
    }
    pub(crate) fn script_of(&self, id: u32, entry: &LazyEntry) -> u32 {
        if entry.script == OVERFLOW_SCRIPT {
            self.overflow.get(&id).map_or(0, |overflow| overflow.script)
        } else {
            u32::from(entry.script)
        }
    }
    pub(crate) fn length_of(&self, id: u32, entry: &LazyEntry) -> u16 {
        if entry.inline_length() == OVERFLOW_LEN {
            self.overflow.get(&id).map_or(0, |overflow| overflow.length)
        } else {
            entry.inline_length()
        }
    }
    pub(crate) fn plan_len_of(&self, id: u32, entry: &LazyEntry) -> u16 {
        if entry.inline_plan_len() == OVERFLOW_PLAN_LEN {
            self.overflow
                .get(&id)
                .map_or(0, |overflow| overflow.plan_len)
        } else {
            entry.inline_plan_len()
        }
    }
    #[optimize(size)]
    pub(crate) fn add_entry(&mut self, new: NewLazyEntry) -> (u32, usize) {
        self.created = self.created.wrapping_add(1);
        let (snap_id, overflow_compiler) = self.add_snapshot(new.compiler);
        let script_overflow = new.script >= u32::from(OVERFLOW_SCRIPT);
        let length_overflow = new.length >= OVERFLOW_LEN;
        let plan_overflow = new.plan_len >= OVERFLOW_PLAN_LEN;
        let snap_overflow = snap_id == OVERFLOW_SNAP;
        let priv_overflow = new.priv_idx != 0;
        let has_overflow =
            script_overflow || length_overflow || plan_overflow || snap_overflow || priv_overflow;
        let inline_len = if length_overflow {
            OVERFLOW_LEN
        } else {
            new.length
        };
        let inline_plan_len = if plan_overflow {
            OVERFLOW_PLAN_LEN
        } else {
            new.plan_len
        };
        let flags_ctx = LazyEntry::pack_flags_ctx(
            new.chunk_flags,
            new.ctx_bits,
            has_overflow,
            inline_len,
            inline_plan_len,
        );
        let entry = LazyEntry {
            source_start: new.source_start,
            source_end: new.source_end,
            name_atom: new.name,
            plan_start: new.plan_start,
            flags_ctx,
            script: if script_overflow {
                OVERFLOW_SCRIPT
            } else {
                new.script as u16
            },
            snap_id,
        };
        if let Some(Some(script)) = self.scripts.get_mut(new.script as usize) {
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
        if has_overflow {
            self.overflow.insert(
                id,
                LazyOverflow {
                    script: if script_overflow { new.script } else { 0 },
                    length: if length_overflow { new.length } else { 0 },
                    plan_len: if plan_overflow { new.plan_len } else { 0 },
                    priv_idx: if priv_overflow { new.priv_idx } else { 0 },
                    compiler: overflow_compiler,
                },
            );
        }
        self.pending.push(id);
        (
            id,
            core::mem::size_of::<LazyEntry>() + usize::from(new.plan_len) * 8,
        )
    }
    #[optimize(size)]
    pub(crate) fn take_entry(&mut self, id: u32) -> Option<TakenLazyEntry> {
        let slot = self.entries.get_mut(id as usize)?;
        if !slot.is_live() {
            return None;
        }
        let entry = core::mem::replace(slot, LazyEntry::vacant());
        let overflow = if entry.ctx_flag(CTX_HAS_OVERFLOW) {
            self.overflow.remove(&id)
        } else {
            None
        };
        let taken = TakenLazyEntry { entry, overflow };
        self.live_count = self.live_count.saturating_sub(1);
        self.live_plan_items = self
            .live_plan_items
            .saturating_sub(usize::from(taken.plan_len()));
        Some(taken)
    }
    #[optimize(size)]
    pub(crate) fn restore_entry(&mut self, id: u32, taken: TakenLazyEntry) {
        let plan_len = usize::from(taken.plan_len());
        let overflow = taken.overflow;
        if let Some(slot) = self.entries.get_mut(id as usize) {
            *slot = taken.entry;
            self.live_count = self.live_count.saturating_add(1);
            self.live_plan_items = self.live_plan_items.saturating_add(plan_len);
        }
        if let Some(overflow) = overflow {
            self.overflow.insert(id, overflow);
        }
    }
    #[optimize(size)]
    pub(crate) fn finish_taken(&mut self, id: u32, taken: TakenLazyEntry) {
        self.free_entry(id);
        self.release_snapshot(taken.entry.snap_id);
        self.release_script(taken.script());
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
    #[optimize(size)]
    pub(crate) fn undo_pending(&mut self) -> usize {
        let mut bytes = 0;
        for id in core::mem::take(&mut self.pending) {
            if let Some(taken) = self.take_entry(id) {
                bytes += taken.bytes();
                self.entry_free.push(id);
                self.release_snapshot(taken.entry.snap_id);
                self.dec_live(taken.script());
            }
        }
        self.plan_descs.truncate(self.pending_plan_mark);
        self.plan_binding_ids.truncate(self.pending_plan_mark);
        bytes
    }
    #[cfg(test)]
    pub(crate) fn set_plan_len(&mut self, id: u32, len: u16) {
        let inline = len.min(OVERFLOW_PLAN_LEN);
        if let Some(entry) = self.entry_mut(id) {
            entry.flags_ctx = (entry.flags_ctx & !(0x3F << PLAN_LEN_SHIFT))
                | (u32::from(inline) << PLAN_LEN_SHIFT);
        }
        if let Some(overflow) = self.overflow.get_mut(&id) {
            overflow.plan_len = len;
        }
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
        if let Some(taken) = self.take_entry(id) {
            self.finish_taken(id, taken);
        }
    }
    /// Gives back what a burst of late functions has left behind the last one that is alive. No
    /// compilation is running then, so nothing has to be undone any more.
    #[optimize(size)]
    pub(crate) fn trim(&mut self) {
        self.pending.clear();
        if self.live_count == 0 {
            self.entries.clear();
            self.entry_free.clear();
            self.plan_descs.clear();
            self.plan_binding_ids.clear();
            self.privates.clear();
            self.snapshots.clear();
            self.snapshot_free.clear();
            self.overflow = SmallMap::default();
            self.last_snapshot = 0;
            self.live_plan_items = 0;
            self.privates_bytes = 0;
            trim_list(&mut self.entries);
            trim_list(&mut self.entry_free);
            trim_list(&mut self.plan_descs);
            trim_list(&mut self.plan_binding_ids);
            trim_list(&mut self.privates);
            trim_list(&mut self.snapshots);
            trim_list(&mut self.snapshot_free);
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
        let entries = &self.entries;
        self.overflow.retain(|&id, _| {
            entries
                .get(id as usize)
                .is_some_and(|entry| entry.is_live())
        });
        if self.overflow.is_empty() && self.overflow.capacity() > 0 {
            self.overflow = SmallMap::default();
        }
        trim_list(&mut self.entries);
        trim_list(&mut self.entry_free);
        cut_scripts(&mut self.scripts, &mut self.script_free);
        cut_snapshots(&mut self.snapshots, &mut self.snapshot_free);
        if self.last_snapshot as usize > self.snapshots.len() {
            self.last_snapshot = 0;
        }
        if self.plan_descs.len() > 1024 && self.live_plan_items * 2 < self.plan_descs.len() {
            self.compact_plans();
        }
    }
    #[optimize(size)]
    fn compact_plans(&mut self) {
        let old_descs = core::mem::take(&mut self.plan_descs);
        let old_ids = core::mem::take(&mut self.plan_binding_ids);
        let mut descs = Vec::with_capacity(self.live_plan_items);
        let mut ids = Vec::with_capacity(self.live_plan_items);
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if !entry.is_live() {
                continue;
            }
            let plan_len = if entry.inline_plan_len() == OVERFLOW_PLAN_LEN {
                self.overflow
                    .get(&(index as u32))
                    .map_or(0, |overflow| overflow.plan_len)
            } else {
                entry.inline_plan_len()
            };
            if plan_len == 0 {
                entry.plan_start = 0;
                continue;
            }
            let start = entry.plan_start as usize;
            let end = start + usize::from(plan_len);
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
            + self.snapshots.capacity() * core::mem::size_of::<Option<LazySnapshotSlot>>()
            + self.snapshot_free.capacity() * core::mem::size_of::<u16>()
            + self.overflow.capacity()
                * (core::mem::size_of::<u32>() + core::mem::size_of::<LazyOverflow>())
            + ids
    }
    pub fn script_source(&self, script: u32) -> Option<SourceText> {
        let script = self.scripts.get(script as usize)?.as_ref()?;
        Some(Arc::clone(&script.source))
    }
    pub(crate) fn script_source_ref(&self, script: u32) -> Option<&SourceText> {
        let script = self.scripts.get(script as usize)?.as_ref()?;
        Some(&script.source)
    }
    pub(crate) fn script_url_ref(&self, script: u32) -> Option<&Arc<str>> {
        let script = self.scripts.get(script as usize)?.as_ref()?;
        script.url.as_ref()
    }
    pub(crate) fn script_info(&self, script: u32) -> Option<(SourceText, Option<Arc<str>>, u32)> {
        let slot = self.scripts.get(script as usize)?.as_ref()?;
        Some((
            Arc::clone(&slot.source),
            slot.url.clone(),
            slot.chunk_source,
        ))
    }
    pub(crate) fn set_script_chunk_source(&mut self, script: u32, sid: u32) {
        if let Some(Some(slot)) = self.scripts.get_mut(script as usize) {
            slot.chunk_source = sid;
        }
    }
    #[optimize(size)]
    pub(crate) fn set_url_for_chunks(
        &mut self,
        chunks: &ChunkArena,
        mark: ChunkMark,
        url: Arc<str>,
        sid: u32,
    ) {
        let mut last_script = u32::MAX;
        for &chunk_id in chunks.since(mark) {
            let Some(chunk) = chunks.get(chunk_id) else {
                continue;
            };
            let ChunkStorage::Lazy(lazy_id) = &chunk.storage else {
                continue;
            };
            let Some(entry) = self.entry(*lazy_id) else {
                continue;
            };
            let script = self.script_of(*lazy_id, entry);
            if script == last_script {
                continue;
            }
            if let Some(Some(slot)) = self.scripts.get_mut(script as usize) {
                slot.url = Some(Arc::clone(&url));
                if sid != 0 {
                    slot.chunk_source = sid;
                }
            }
            last_script = script;
        }
    }
    pub fn release_script(&mut self, script: u32) {
        if self.dec_live(script) {
            self.clear_script(script);
        }
    }
    /// Returns approximate retained bytes and live counts for measurement.
    #[optimize(size)]
    pub fn mem_stats(&self) -> LazyMemStats {
        let mut stats = LazyMemStats::default();
        let mut seen_snaps: SmallSet<usize> = SmallSet::default();
        let mut seen_parents: SmallSet<usize> = SmallSet::default();
        let mut seen_scopes: SmallSet<usize> = SmallSet::default();
        for script in self.scripts.iter().flatten() {
            if script.live > 0 {
                stats.script_bytes += script.source.len() as u64;
            }
        }
        stats.entry_bytes = self.live_bytes() as u64;
        for (index, entry) in self.entries.iter().enumerate() {
            if !entry.is_live() {
                continue;
            }
            stats.live_entries += 1;
            if let Some(snapshot) = self.snapshot_of(index as u32, entry)
                && seen_snaps.insert(Arc::as_ptr(snapshot) as usize)
            {
                stats.snapshot_count += 1;
                stats.snapshot_bytes +=
                    snapshot_bytes(snapshot, &mut seen_parents, &mut seen_scopes);
            }
        }
        stats
    }
    #[optimize(size)]
    pub fn visit_atoms(&self, visit: &mut impl FnMut(Atom)) {
        for privates in &self.privates {
            for &atom in privates.iter() {
                visit(atom);
            }
        }
        for entry in self.entries.iter().filter(|entry| entry.is_live()) {
            visit(entry.property_name());
        }
        let mut seen_snaps: SmallSet<usize> = SmallSet::default();
        let mut seen_parents: SmallSet<usize> = SmallSet::default();
        let mut seen_scopes: SmallSet<usize> = SmallSet::default();
        let snapshots = self
            .snapshots
            .iter()
            .flatten()
            .map(|slot| &slot.snapshot)
            .chain(self.overflow.values().filter_map(|o| o.compiler.as_ref()));
        for snapshot in snapshots {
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
    seen_parents: &mut SmallSet<usize>,
    seen_scopes: &mut SmallSet<usize>,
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
    seen_scopes: &mut SmallSet<usize>,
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
fn cut_snapshots(snapshots: &mut Vec<Option<LazySnapshotSlot>>, free: &mut Vec<u16>) {
    let len = snapshots
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |at| at + 1);
    if len < snapshots.len() {
        snapshots.truncate(len);
    }
    free.retain(|&id| (id as usize) <= len);
    trim_list(snapshots);
    trim_list(free);
}
fn snapshot_bytes(
    snapshot: &LazyCompilerSnapshot,
    seen_parents: &mut SmallSet<usize>,
    seen_scopes: &mut SmallSet<usize>,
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
            + parent.const_regs.capacity() * core::mem::size_of::<(u8, crate::value::Value)>();
    }
    for frame in &snapshot.private_scopes {
        bytes += frame.capacity() * 8;
    }
    bytes += snapshot.private_scopes.capacity() * 24;
    bytes as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_privates_dedupes_and_reports_overflow() {
        let mut store = LazyStore::default();
        assert_eq!(store.push_privates(&[]).expect("empty"), 0);
        assert_eq!(store.push_privates(&[Atom(1)]).expect("first"), 1);
        assert_eq!(store.push_privates(&[Atom(1)]).expect("same tail"), 1);
        assert_eq!(store.push_privates(&[Atom(2)]).expect("second"), 2);
        while store.privates.len() < usize::from(u16::MAX) {
            let atom = Atom(store.privates.len() as u32 + 3);
            store.privates.push(Box::from([atom]));
        }
        assert_eq!(store.push_privates(&[Atom(2)]).expect("existing"), 2);
        let error = store
            .push_privates(&[Atom(u32::MAX)])
            .expect_err("private scope overflow");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, "too many private scopes");
    }
}
