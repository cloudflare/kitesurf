// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The table of compiled code. Freed numbers are given out again, so whatever remembers the
//! number of a chunk must be known to `gc::code`, or it would run other code later.

use core::mem::{replace, size_of, size_of_val};
use core::sync::atomic::{AtomicU64, Ordering};
use alloc::sync::Arc;
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::{
    Chunk, ChunkFlags, ChunkStorage, Entry, InlineCache, SourceText, SwappedChunk, UpvalueDesc,
    VerifiedChunkBody, WeakSourceText,
};
use super::source_text::{ChunkArenaCold, ChunkSource, is_function_text};
use crate::atom::Atom;
use crate::compiler::buffers::BufferPool;
use crate::compiler::emit::{CompilerScratch, FuncCtx, FuncStack, ScratchSlot};
use crate::compiler::lazy_store::LazyStore;
use crate::error::Span;
use crate::gc::ReachedCode;
use crate::host::CodeStore;
use crate::parser::LazyRefs;
use crate::parser::ast::AstArena;
use crate::small_map::SmallSet;
use crate::value::{ChunkId, Value};

pub(crate) fn trim_list<T>(list: &mut Vec<T>) {
    let is_large = list.capacity() * size_of::<T>() >= 64 * 1024;
    if is_large && list.len() * 4 <= list.capacity() {
        list.shrink_to_fit();
    }
}

fn push_chunk_slot(chunks: &mut Vec<Chunk>, chunk: Chunk) {
    if chunks.len() == chunks.capacity() && chunks.len() >= 1024 {
        let grow = (chunks.len() >> 2).max(256);
        chunks.reserve_exact(grow);
    }
    chunks.push(chunk);
}

/// A moment before a compilation, to find the chunks that it added. Their numbers need not
/// follow each other. It means nothing after a collection, so no script may run in between.
#[derive(Clone, Copy, Debug)]
pub struct ChunkMark(pub(super) usize);

/// Retained bytecode and metadata counters across one VM's chunk arena and lazy store.
/// Source text totals deduplicate shared script buffers across resident, swapped, and lazy code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeStats {
    pub blocks: usize,
    pub blocks_run: usize,
    pub source_texts: usize,
    pub source_bytes: usize,
    pub packed_bytes: usize,
    pub expanded_bytes: usize,
    pub ic_bytes: usize,
    pub source_map_bytes: usize,
    pub other_bytes: usize,
}

/// Owned arena of compiled chunks indexed by 1-based `ChunkId`.
#[derive(Clone, Debug, Default)]
pub struct ChunkArena {
    chunks: Vec<Chunk>,
    swap_key: [u64; 2],
    builtin_len: usize,
    /// Places in the middle of the table that are free. The last one is used first.
    /// Free places at the end of the table are cut off instead.
    free: Vec<ChunkId>,
    /// What was compiled since the last collection, in this order.
    /// A `ChunkMark` is a position in it.
    pub(super) recent: Vec<ChunkId>,
    pub(super) sources: Vec<Option<ChunkSource>>,
    pub(super) source_free: Vec<u32>,
    pub(super) cold: Option<Box<ChunkArenaCold>>,
    /// Older chunks that were given other constants since then.
    /// They can be in the list more than once.
    pub(super) renewed: Vec<ChunkId>,
    /// Chunks that something outside the VM knows by number.
    /// No collection can see that, so they stay for good.
    held: Vec<ChunkId>,
    /// Stored code of chunks that are gone. A collection has no access to the store, so the
    /// next call that has it passes these on.
    unwanted: Vec<(u64, u32)>,
    pub(crate) body_bytes: usize,
    text_bytes: usize,
    evictions: u32,
    #[cfg(test)]
    compiled: u64,
    /// Texts counted in `text_bytes`, kept weak so sweep subtracts each once. A living JS string
    /// counts the text it shares itself, so that one gets in here only when code outlives it.
    counted_texts: Vec<(WeakSourceText, usize)>,
    scratch: ScratchSlot,
}

static NEXT_SWAP_KEY: AtomicU64 = AtomicU64::new(1);

fn next_swap_key(arena: &ChunkArena) -> [u64; 2] {
    let sequence = NEXT_SWAP_KEY.fetch_add(1, Ordering::Relaxed);
    let address = arena as *const ChunkArena as usize as u64;
    let seed = sequence ^ address.rotate_left(17);
    let mix = |value: u64| {
        let mut z = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    [mix(seed), mix(seed ^ 0xa5a5_5a5a_dead_beef)]
}

impl ChunkArena {
    /// Creates an empty chunk arena.
    pub fn new() -> Self {
        let mut arena = Self::default();
        let key = next_swap_key(&arena);
        arena.swap_key = key;
        arena
    }

    pub(crate) fn swap_key(&self) -> [u64; 2] {
        self.swap_key
    }

    #[allow(clippy::vec_box, clippy::type_complexity)]
    pub(crate) fn take_compiler_scratch(
        &mut self,
    ) -> (FuncStack, BufferPool, Vec<Box<FuncCtx>>, Vec<bool>) {
        if let Some(scratch) = self.scratch.0.as_deref_mut() {
            return (
                core::mem::take(&mut scratch.funcs),
                core::mem::take(&mut scratch.buffers),
                core::mem::take(&mut scratch.spare_funcs),
                core::mem::take(&mut scratch.scratch_jump),
            );
        }
        (
            FuncStack::default(),
            BufferPool::default(),
            Vec::new(),
            Vec::new(),
        )
    }

    #[allow(clippy::vec_box)]
    pub(crate) fn return_compiler_scratch(
        &mut self,
        mut funcs: FuncStack,
        mut buffers: BufferPool,
        mut spare_funcs: Vec<Box<FuncCtx>>,
        mut scratch_jump: Vec<bool>,
    ) {
        funcs.trim_for_reuse();
        buffers.trim_for_reuse();
        spare_funcs.truncate(3);
        if spare_funcs.capacity() > 4 {
            spare_funcs = Vec::new();
        }
        scratch_jump.clear();
        if scratch_jump.capacity() > 4096 {
            scratch_jump = Vec::new();
        }
        let scratch: &mut CompilerScratch = self.scratch.0.get_or_insert_with(Default::default);
        scratch.funcs = funcs;
        scratch.buffers = buffers;
        scratch.spare_funcs = spare_funcs;
        scratch.scratch_jump = scratch_jump;
    }

    pub(crate) fn take_parser_scratch(
        &mut self,
        source_len: usize,
    ) -> (Option<AstArena>, Option<Box<LazyRefs>>) {
        let (mut arena, lazy_refs) = match self.scratch.0.as_deref_mut() {
            Some(scratch) => (scratch.ast_arena.take(), scratch.lazy_refs.take()),
            None => (None, None),
        };
        if let Some(arena) = arena.as_mut() {
            arena.reserve_for_source(source_len);
        }
        (arena, lazy_refs)
    }

    pub(crate) fn take_ast_arena(&mut self, source_len: usize) -> Option<AstArena> {
        let mut arena = match self.scratch.0.as_deref_mut() {
            Some(scratch) => scratch.ast_arena.take(),
            None => None,
        };
        if let Some(arena) = arena.as_mut() {
            arena.reserve_for_source(source_len);
        }
        arena
    }

    pub(crate) fn return_lazy_refs(&mut self, lazy_refs: Option<Box<LazyRefs>>) {
        if let Some(mut lazy_refs) = lazy_refs {
            lazy_refs.clear_for_reuse();
            let scratch = self.scratch.0.get_or_insert_with(Default::default);
            scratch.lazy_refs = Some(lazy_refs);
        }
    }

    #[cfg(test)]
    pub(crate) fn scratch_ast_stats(&self) -> Option<(usize, usize, usize)> {
        let arena = self.scratch.0.as_deref()?.ast_arena.as_ref()?;
        Some((arena.exprs.len(), arena.stmts.len(), arena.addr()))
    }

    pub(crate) fn return_ast_arena(&mut self, mut arena: AstArena) {
        let hint = crate::platform::cell_table_addr();
        if (hint == 0 || arena.addr() < hint) && arena.clear_for_reuse() {
            arena.shrink_if_large();
            let scratch = self.scratch.0.get_or_insert_with(Default::default);
            scratch.ast_arena = Some(arena);
        }
    }

    /// Inserts a verified resident body and returns its `ChunkId`.
    pub fn push(&mut self, body: VerifiedChunkBody) -> ChunkId {
        self.push_chunk(Chunk::resident(body))
    }

    pub(crate) fn push_lazy(&mut self, lazy_id: u32) -> ChunkId {
        self.push_chunk(Chunk::lazy(lazy_id))
    }

    fn push_chunk(&mut self, chunk: Chunk) -> ChunkId {
        self.body_bytes += chunk.bytes();
        let id = self.upcoming(0);
        self.free.pop();
        match self.chunks.get_mut(id.index()) {
            Some(place) => *place = chunk,
            None => push_chunk_slot(&mut self.chunks, chunk),
        }
        self.recent.push(id);
        #[cfg(test)]
        {
            self.compiled = self.compiled.wrapping_add(1);
        }
        id
    }

    pub(crate) fn set_text_span(&mut self, id: ChunkId, span: Span) {
        if self
            .get(id)
            .and_then(Chunk::as_resident)
            .is_some_and(|body| body.source_span == span)
        {
            if let Some(cold) = self.cold.as_deref_mut() {
                cold.text_spans.remove(&id);
            }
            return;
        }
        if is_function_text(span) {
            self.cold_mut().text_spans.insert(id, span);
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.text_spans.remove(&id);
        }
    }

    pub(crate) fn shift_text_spans<E>(
        &mut self,
        mark: ChunkMark,
        mut shift: impl FnMut(Span) -> Result<Span, E>,
    ) -> Result<(), E> {
        if self
            .cold
            .as_deref()
            .is_none_or(|cold| cold.text_spans.is_empty())
        {
            return Ok(());
        }
        let Some(cold) = self.cold.as_deref_mut() else {
            return Ok(());
        };
        for &id in self.recent.get(mark.0..).unwrap_or(&[]) {
            if let Some(span) = cold.text_spans.get_mut(&id)
                && span.start != span.end
            {
                let moved = shift(*span)?;
                *span = moved;
            }
        }
        Ok(())
    }

    /// The number that a chunk gets when `count` others are added before it. The single-pass
    /// compiler refers to its functions before it knows whether it can keep them.
    pub(crate) fn upcoming(&self, count: usize) -> ChunkId {
        match self.free.len().checked_sub(count + 1) {
            Some(place) => self.free[place],
            None => ChunkId::from_index(self.chunks.len() + count - self.free.len()),
        }
    }

    /// Keeps a chunk whose number is remembered outside the VM.
    /// Its code can then run at any time.
    pub(crate) fn hold(&mut self, id: ChunkId) {
        self.held.push(id);
    }

    /// The chunks of the engine itself. Natives and the realm find some of them in ways that no
    /// collection knows, so all of them stay.
    pub(crate) fn builtins(&self) -> impl Iterator<Item = ChunkId> + use<> {
        (0..self.builtin_len).map(ChunkId::from_index)
    }

    pub(crate) fn held(&self) -> &[ChunkId] {
        &self.held
    }

    #[cfg(test)]
    pub(crate) fn compiled_count(&self) -> u64 {
        self.compiled
    }

    #[cfg(test)]
    pub(crate) fn set_evictions_for_test(&mut self, evictions: u32) {
        self.evictions = evictions;
    }

    #[inline(always)]
    pub(crate) fn evictions(&self) -> u32 {
        self.evictions
    }

    pub(crate) fn note_eviction(&mut self) {
        self.evictions = self.evictions.saturating_add(1);
    }

    #[cfg(test)]
    pub(crate) fn set_evictions(&mut self, value: u32) {
        self.evictions = value;
    }

    pub fn mark(&self) -> ChunkMark {
        ChunkMark(self.recent.len())
    }

    pub(crate) fn since(&self, mark: ChunkMark) -> &[ChunkId] {
        self.recent.get(mark.0..).unwrap_or(&[])
    }

    /// Drops the chunks that were added after `mark`. The numbers go back in reverse, so that
    /// the next attempt gets the same ones.
    pub(crate) fn truncate(&mut self, mark: ChunkMark) {
        while self.recent.len() > mark.0
            && let Some(id) = self.recent.pop()
        {
            let chunk = self.get(id);
            let bytes = chunk.map_or(0, Chunk::bytes);
            let resident = chunk.is_some_and(|chunk| chunk.as_resident().is_some());
            if resident {
                self.note_eviction();
            }
            self.body_bytes = self.body_bytes.saturating_sub(bytes);
            self.give_back(id);
        }
    }

    fn give_back(&mut self, id: ChunkId) -> bool {
        if id.index() + 1 == self.chunks.len() {
            self.chunks.pop();
        } else if let Some(place) = self.chunks.get_mut(id.index()) {
            *place = Chunk::with_storage(ChunkStorage::Freed(Atom::INVALID));
            self.free.push(id);
        }
        self.cold
            .as_deref_mut()
            .is_some_and(|cold| cold.remove_chunk(id))
    }

    /// Frees the code that a full collection did not reach, and returns how many chunks it was.
    /// Those that a stack trace mentions only keep their name, their URL and the script, in which
    /// the trace still has to count lines.
    #[optimize(size)]
    pub(crate) fn sweep(&mut self, reached: &ReachedCode, lazy: &mut LazyStore) -> usize {
        self.free.clear();
        if let Some(scratch) = self.scratch.0.as_deref_mut() {
            scratch.clear_on_sweep();
        }
        // This is only needed while something is being compiled, and it never is during a
        // collection. The first compilation of a page would leave a lot of memory in it.
        self.constants_are_marked();
        self.body_bytes = reached.bytes();
        let mut freed = 0;
        let mut dropped_source = false;
        reached.each_unreached(self.chunks.len(), |id| {
            let is_named = reached.is_named(id);
            freed += usize::from(self.strip(id, is_named, lazy));
            if !is_named {
                dropped_source |= self.give_back(id);
            }
        });
        if freed > 0 || dropped_source {
            self.sweep_sources();
        }
        self.body_bytes += lazy.live_bytes();
        if freed > 0 {
            self.note_eviction();
        }
        self.counted_texts.retain(|(weak, len)| {
            if weak.strong_count() > 0 {
                return true;
            }
            self.text_bytes = self.text_bytes.saturating_sub(*len);
            false
        });
        self.trim();
        lazy.trim();
        freed
    }

    /// A burst of code leaves room behind like one of objects does. The table itself ends at the
    /// last chunk that is alive already, but numbers in front of it cannot change.
    #[optimize(size)]
    fn trim(&mut self) {
        trim_list(&mut self.chunks);
        trim_list(&mut self.free);
        trim_list(&mut self.held);
        trim_list(&mut self.unwanted);
        trim_list(&mut self.counted_texts);
        if self.cold.as_deref().is_some_and(ChunkArenaCold::is_empty) {
            self.cold = None;
        }
    }

    /// The memory of the table and its lists, in use or not.
    /// The code itself is not part of it.
    #[cfg(all(test, not(feature = "gc_zeal")))]
    pub(crate) fn capacity_bytes(&self) -> usize {
        let ids = self.free.capacity() + self.recent.capacity() + self.held.capacity();
        self.chunks.capacity() * size_of::<Chunk>()
            + ids * size_of::<ChunkId>()
            + self.unwanted.capacity() * size_of::<(u64, u32)>()
            + self.counted_texts.capacity() * size_of::<(WeakSourceText, usize)>()
            + self.sources.capacity() * size_of::<Option<ChunkSource>>()
            + self.source_free.capacity() * size_of::<u32>()
    }

    /// Drops everything but what a stack trace needs, and returns whether there was more.
    /// The entry of a function that was never called goes with its stub.
    #[optimize(size)]
    fn strip(&mut self, id: ChunkId, is_named: bool, lazy: &mut LazyStore) -> bool {
        let Some(chunk) = self.get(id) else {
            return false;
        };
        let anon = self.is_anonymous_source(id);
        let name;
        let mut named_sid = 0;
        let mut lazy_source = None;
        match &chunk.storage {
            ChunkStorage::Freed(_) => return false,
            ChunkStorage::Resident(body) => {
                name = if anon {
                    Atom::INVALID
                } else {
                    body.property_name()
                };
                if is_named {
                    named_sid = self.source_id_of_body(id, body);
                }
            }
            ChunkStorage::Swapped(meta) => {
                name = if anon {
                    Atom::INVALID
                } else if meta.name.is_invalid() {
                    meta.inferred_name
                } else {
                    meta.name
                };
                if is_named {
                    named_sid = meta.source_id;
                }
            }
            ChunkStorage::Lazy(lazy_id) => {
                let entry = lazy.entry(*lazy_id);
                name = if anon {
                    Atom::INVALID
                } else {
                    entry.map_or(Atom::INVALID, |entry| entry.property_name())
                };
                if is_named {
                    lazy_source =
                        entry.and_then(|entry| lazy.script_info(lazy.script_of(*lazy_id, entry)));
                }
            }
        }
        if let Some((source, url, cached_sid)) = lazy_source {
            named_sid = self.ensure_source(cached_sid, &source, url.as_ref());
        }
        if is_named && named_sid != 0 {
            self.cold_mut().freed_sources.insert(id, named_sid);
        }
        if let Some(cold) = self.cold.as_deref_mut() {
            cold.strip_chunk(id);
        }
        let Some(chunk) = self.get_mut(id) else {
            return false;
        };
        match replace(&mut chunk.storage, ChunkStorage::Freed(name)) {
            ChunkStorage::Freed(_) => false,
            ChunkStorage::Swapped(meta) => {
                self.unwanted.push((meta.key, meta.byte_len));
                true
            }
            ChunkStorage::Resident(body) => {
                if let Some(id) = body.lazy_id() {
                    lazy.forget(id);
                }
                true
            }
            ChunkStorage::Lazy(lazy_id) => {
                lazy.forget(lazy_id);
                true
            }
        }
    }

    pub(crate) fn drop_unwanted(&mut self, store: &dyn CodeStore) {
        for (key, len) in self.unwanted.drain(..) {
            if let Ok(key) = u32::try_from(key) {
                store.release(key, len as usize);
            }
        }
    }

    /// Memory of the code that the page has added. Between two collections this leaves out what
    /// caches add and what eviction saves. The builtins are the same for every page.
    pub(crate) fn page_bytes(&self) -> usize {
        if self.builtin_len == 0 {
            return 0;
        }
        self.body_bytes + self.text_bytes
    }

    /// Records the text of a script that was just compiled. Without functions, nothing asks for
    /// it later, and then it is not kept.
    pub(crate) fn add_source(&mut self, mark: ChunkMark, source: &SourceText) -> u32 {
        let has_lazy = self.since(mark).iter().any(|&id| {
            matches!(
                self.get(id).map(|chunk| &chunk.storage),
                Some(ChunkStorage::Lazy(_))
            )
        });
        let holders = Arc::strong_count(source);
        let sid = self.set_source_text_id(mark, source);
        if Arc::strong_count(source) > holders || has_lazy {
            self.text_bytes += source.len();
            self.counted_texts
                .push((Arc::downgrade(source), source.len()));
        }
        sid
    }

    /// Counts texts whose strings are gone while code still refers to them.
    /// `ExternalBinary::keep_text` has found them.
    pub(crate) fn adopt_texts(&mut self, texts: Vec<(WeakSourceText, usize)>) {
        self.text_bytes += texts.iter().map(|(_, len)| len).sum::<usize>();
        self.counted_texts.extend(texts);
    }

    /// Marks every chunk compiled so far as engine code. Builtins written in JS
    /// must not show their helper functions in the page's stack traces.
    pub(crate) fn mark_builtins(&mut self) {
        self.builtin_len = self.chunks.len();
        // Code of the page in one of these places would count as engine code.
        // That code may read the hidden globals.
        self.free.clear();
        self.body_bytes = 0;
        self.text_bytes = 0;
        self.counted_texts.clear();
        self.scratch
            .0
            .get_or_insert_with(Default::default)
            .seed_low_heap();
    }

    /// Marks the chunks added after `mark` as engine code that a page needed only now.
    /// Like all code of the page, it goes when its last function does.
    pub(crate) fn mark_late_builtins(&mut self, mark: ChunkMark) {
        let recent = self.recent.get(mark.0..).unwrap_or(&[]);
        if recent.is_empty() {
            return;
        }
        let cold = self.cold.get_or_insert_with(Default::default);
        for &id in recent {
            cold.late_builtins.insert(id);
        }
    }

    pub(crate) fn is_builtin(&self, id: ChunkId) -> bool {
        id.index() < self.builtin_len
            || self
                .cold
                .as_deref()
                .is_some_and(|cold| cold.late_builtins.contains(&id))
    }

    /// Replaces a stub chunk in place with the newly compiled root, which was added last. The
    /// closures of the function refer to the stub, so its number has to stay.
    pub(crate) fn replace_lazy_chunk(&mut self, target: ChunkId, root: ChunkId) -> bool {
        if target != root {
            if self.recent.last() != Some(&root) || self.get(target).is_none() {
                return false;
            }
            let Some(chunk) = self.get_mut(root) else {
                return false;
            };
            let storage = replace(&mut chunk.storage, ChunkStorage::Freed(Atom::INVALID));
            self.recent.pop();
            self.give_back(root);
            if let Some(stub) = self.get_mut(target) {
                let inferred = stub.as_resident().map(|body| body.inferred_name);
                stub.storage = storage;
                if let (Some(name), Some(body)) = (inferred, stub.as_verified_mut()) {
                    body.set_inferred_name(name);
                }
                // The stub had fewer registers.
                // Whatever a call wants to know is worked out again.
                stub.entry = Entry::default();
            }
            self.renew_constants(target);
            // Cached getter targets never name a stub, so replacing one keeps their bodies
            // and entries valid; only eviction and sweep invalidate cached code.
        }
        if let Some(body) = self.get_mut(target).and_then(|c| c.as_verified_mut()) {
            body.mark_has_run();
        }
        true
    }

    /// Returns the chunks that this one can start or create functions of.
    /// They do not know it in turn, so a function outlives the script that created it.
    pub(crate) fn parts(&self, id: ChunkId) -> impl Iterator<Item = ChunkId> + '_ {
        let children = self.get(id).map_or(&[][..], Chunk::child_chunks);
        children
            .iter()
            .copied()
            .chain(self.prologue(id).and_then(|prologue| prologue.chunk))
    }

    /// Returns a shared reference to `id`.
    #[inline]
    pub fn get(&self, id: ChunkId) -> Option<&Chunk> {
        self.chunks.get(id.index())
    }

    /// Returns a mutable reference to `id`.
    #[inline]
    pub(crate) fn get_mut(&mut self, id: ChunkId) -> Option<&mut Chunk> {
        self.chunks.get_mut(id.index())
    }

    /// Returns the size of the table, which is also the highest number of a chunk.
    /// Some places can be free.
    #[inline]
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    /// Returns `true` when empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// Returns the number of places in the table that are in use.
    /// That includes the names which stack traces still need.
    pub fn used_len(&self) -> usize {
        self.chunks.len() - self.free.len()
    }

    pub(crate) fn verified_mut(&mut self) -> impl Iterator<Item = &mut VerifiedChunkBody> {
        self.chunks.iter_mut().filter_map(Chunk::as_verified_mut)
    }

    /// Visits the constants of all chunks, also of those that nothing can run any more. Only a
    /// full collection finds out which ones these are.
    pub(crate) fn visit_constants(&self, visit: &mut impl FnMut(Value)) {
        for chunk in &self.chunks {
            for &value in chunk.constants() {
                visit(value);
            }
        }
    }

    pub(crate) fn visit_atoms(&self, mut visit: impl FnMut(Atom)) {
        for chunk in &self.chunks {
            match &chunk.storage {
                ChunkStorage::Resident(body) => body.referenced_atoms().for_each(&mut visit),
                ChunkStorage::Swapped(meta) => meta.atoms.iter().copied().for_each(&mut visit),
                ChunkStorage::Lazy(_) => {}
                ChunkStorage::Freed(name) => visit(*name),
            }
        }
    }

    /// Counts distinct retained source texts and their total bytes across chunks and lazy entries.
    /// Shared `SourceText` allocations are deduplicated by `Arc` identity so each is counted once.
    #[optimize(size)]
    pub fn source_stats(&self, lazy: &LazyStore) -> (usize, usize) {
        let mut seen: SmallSet<usize> = SmallSet::default();
        let mut texts = 0usize;
        let mut bytes = 0usize;
        for slot in self.sources.iter().flatten() {
            if let Some(source) = &slot.text
                && seen.insert(Arc::as_ptr(source) as usize)
            {
                texts += 1;
                bytes += source.len();
            }
        }
        for script in lazy.scripts.iter().flatten() {
            if script.live > 0 && seen.insert(Arc::as_ptr(&script.source) as usize) {
                texts += 1;
                bytes += script.source.len();
            }
        }
        (texts, bytes)
    }

    /// Aggregates bytecode, source text, and metadata counters across all chunks and lazy scripts.
    /// Held source texts are counted once per distinct allocation rather than summed per function.
    #[optimize(size)]
    pub fn code_stats(&self, lazy: &LazyStore) -> CodeStats {
        let mut blocks_run = 0usize;
        let mut packed_bytes = 0usize;
        let mut expanded_bytes = 0usize;
        let mut ic_bytes = 0usize;
        let mut source_map_bytes = 0usize;
        let mut other_bytes = 0usize;
        for chunk in &self.chunks {
            let body = match &chunk.storage {
                ChunkStorage::Resident(body) => body,
                ChunkStorage::Swapped(meta) => {
                    other_bytes += size_of::<SwappedChunk>()
                        + size_of_val(&*meta.roots)
                        + size_of_val(&*meta.atoms)
                        + size_of_val(&*meta.children);
                    continue;
                }
                ChunkStorage::Lazy(_) => continue,
                ChunkStorage::Freed(_) => continue,
            };
            let code_bytes = body.code.len() * size_of::<u32>();
            if body.flags.has(ChunkFlags::HAS_RUN) {
                blocks_run += 1;
                expanded_bytes += code_bytes;
            } else {
                packed_bytes += code_bytes;
            }
            ic_bytes +=
                body.ics.len() * size_of::<InlineCache>() + body.ic_atoms.len() * size_of::<Atom>();
            source_map_bytes += body.span_bytes();
            other_bytes += body.consts.len() * size_of::<Value>()
                + size_of_val(body.atoms())
                + body.upvalues.len() * size_of::<UpvalueDesc>()
                + size_of_val(body.handlers())
                + size_of_val(body.child_chunks())
                + size_of_val(body.const_arrays())
                + body
                    .const_arrays()
                    .iter()
                    .map(super::ConstArray::heap_bytes)
                    .sum::<usize>()
                + size_of_val(body.class_defs())
                + body
                    .class_defs()
                    .iter()
                    .map(super::ClassDef::heap_bytes)
                    .sum::<usize>();
        }
        let (source_texts, source_bytes) = self.source_stats(lazy);
        CodeStats {
            blocks: self.used_len(),
            blocks_run,
            source_texts,
            source_bytes,
            packed_bytes,
            expanded_bytes,
            ic_bytes,
            source_map_bytes,
            other_bytes,
        }
    }
}

#[cfg(test)]
#[path = "arena_tests.rs"]
mod tests;
