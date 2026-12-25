// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The table of compiled code. Freed numbers are given out again, so whatever remembers the
//! number of a chunk must be known to `gc::code`, or it would run other code later.

use core::mem::{replace, size_of, size_of_val};
use std::sync::Arc;

use super::{
    Chunk, ChunkBody, ChunkFlags, ChunkStorage, Entry, InlineCache, SourceText, SwappedChunk,
    UpvalueDesc, WeakSourceText,
};
use super::source_text::is_function_text;
use crate::atom::Atom;
use crate::compiler::lazy_store::LazyStore;
use crate::error::Span;
use crate::gc::ReachedCode;
use crate::host::CodeStore;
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
pub struct ChunkMark(pub(super) usize, pub(super) usize);

/// Owned arena of compiled chunks indexed by 1-based `ChunkId`.
#[derive(Clone, Debug, Default)]
pub struct ChunkArena {
    chunks: Vec<Chunk>,
    builtin_len: usize,
    /// Places in the middle of the table that are free. The last one is used first.
    /// Free places at the end of the table are cut off instead.
    free: Vec<ChunkId>,
    /// What was compiled since the last collection, in this order.
    /// A `ChunkMark` is a position in it.
    pub(super) recent: Vec<ChunkId>,
    pub(super) pending_text: Vec<(ChunkId, Span)>,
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
}

impl ChunkArena {
    pub(crate) fn memory_bytes(
        &self,
        url: &mut impl FnMut(&Arc<str>),
        source: &mut impl FnMut(&SourceText),
    ) -> usize {
        use crate::vm::memory::list;
        let mut bytes = list(&self.chunks)
            + list(&self.free)
            + list(&self.recent)
            + list(&self.pending_text)
            + list(&self.renewed)
            + list(&self.held)
            + list(&self.unwanted)
            + list(&self.counted_texts);
        for chunk in &self.chunks {
            bytes += chunk.bytes() + chunk.prologue.as_deref().map_or(0, size_of_val);
            if let Some(source_url) = &chunk.source_url {
                url(source_url);
            }
            if let Some((text, _)) = &chunk.text {
                source(text);
            }
        }
        bytes
    }

    fn scan_words(code: &[u32], stats: &mut crate::vm::memory::CodeStats) -> (usize, usize) {
        use super::{ExtOp, Opcode, WIDE_SLOT_BASE, decode_a, decode_bx, decode_op};
        use crate::compiler::instruction_words;
        let mut switch_slots = 0usize;
        let mut switch_tables = 0usize;
        let mut pc = 0usize;
        while pc < code.len() {
            let word = code[pc];
            let op = decode_op(word);
            if matches!(
                op,
                Opcode::GetPropIc | Opcode::SetPropIc | Opcode::DefinePropIc | Opcode::CallMethodIc
            ) {
                stats.ic_words += 1;
            }
            if op == Opcode::Ext {
                let sub = decode_a(word);
                if sub == ExtOp::GetWideLocal as u8
                    || sub == ExtOp::SetWideLocal as u8
                    || sub == ExtOp::LoadConstWide as u8
                {
                    stats.wide_words += 1;
                }
            } else if op == Opcode::Mov && decode_bx(word) >= WIDE_SLOT_BASE {
                stats.wide_words += 1;
            }
            if op == Opcode::Switch && code.get(pc + 1) != Some(&super::TYPEOF_SWITCH_TABLE) {
                switch_slots += usize::from(decode_bx(word)) + 1;
                switch_tables += 1;
            }
            pc += instruction_words(word);
        }
        (switch_slots, switch_tables)
    }

    pub(crate) fn code_parts(&self, stats: &mut crate::vm::memory::CodeStats) {
        stats.chunks = self.chunks.len();
        let chunk_size = size_of::<Chunk>();
        stats.chunk_table.add(
            self.chunks.len() * chunk_size,
            self.chunks.capacity() * chunk_size,
            self.chunks.len(),
            usize::from(self.chunks.capacity() > 0),
        );
        stats.free.add_vec(&self.free);
        stats.recent.add_vec(&self.recent);
        stats.pending_text.add_vec(&self.pending_text);
        stats.renewed.add_vec(&self.renewed);
        stats.held.add_vec(&self.held);
        stats.unwanted.add_vec(&self.unwanted);
        stats.counted_texts.add_vec(&self.counted_texts);
        for chunk in &self.chunks {
            chunk.source_url.iter().for_each(|u| stats.add_url(u));
            chunk.text.iter().for_each(|(s, _)| stats.add_source(s));
            match &chunk.storage {
                ChunkStorage::Resident(body) => {
                    if body.lazy_id().is_some() {
                        stats.stubs += 1;
                    } else if body.flags.has(ChunkFlags::HAS_RUN) {
                        stats.run += 1;
                    } else {
                        stats.unrun += 1;
                        stats.unrun_code += body.code.len() * size_of::<u32>();
                    }
                    let body_size = size_of::<ChunkBody>();
                    stats.bodies.add(body_size, body_size, 1, 1);
                    stats.words.add_slice(&body.code);
                    stats.consts.add_vec(&body.consts);
                    stats.ics.add_slice(&body.ics);
                    stats.ic_atoms.add_slice(&body.ic_atoms);
                    stats.pics.add_slice(&body.pics);
                    stats.upvalues.add_vec(&body.upvalues);
                    let mut cold_used = 0usize;
                    if let Some(cold) = body.cold.as_deref() {
                        stats.cold.add(
                            size_of::<super::ChunkCold>(),
                            size_of::<super::ChunkCold>(),
                            1,
                            1,
                        );
                        stats.atoms.add_vec(&cold.atoms);
                        stats.handlers.add_slice(&cold.handlers);
                        stats.children.add_vec(&cold.child_chunks);
                        if !cold.const_arrays.is_empty() {
                            let heap = cold
                                .const_arrays
                                .iter()
                                .map(super::ConstArray::heap_bytes)
                                .sum::<usize>();
                            let bytes = size_of_val(&*cold.const_arrays) + heap;
                            let allocs = 1 + cold
                                .const_arrays
                                .iter()
                                .filter(|a| a.heap_bytes() > 0)
                                .count();
                            stats
                                .const_arrays
                                .add(bytes, bytes, cold.const_arrays.len(), allocs);
                        }
                        cold_used = size_of::<super::ChunkCold>()
                            + cold.atoms.len() * size_of::<Atom>()
                            + size_of_val(&*cold.handlers)
                            + cold.child_chunks.len() * size_of::<ChunkId>()
                            + size_of_val(&*cold.const_arrays)
                            + cold
                                .const_arrays
                                .iter()
                                .map(super::ConstArray::heap_bytes)
                                .sum::<usize>();
                    }
                    let runs = size_of_val(&*body.spans.runs);
                    let index = size_of_val(body.span_index());
                    let span_bytes = runs + index;
                    let span_allocs = usize::from(!body.spans.runs.is_empty())
                        + usize::from(!body.span_index().is_empty());
                    stats.spans.add(
                        span_bytes,
                        span_bytes,
                        body.spans.words as usize,
                        span_allocs,
                    );
                    let (switch_slots, switch_tables) = Self::scan_words(&body.code, stats);
                    if switch_slots > 0 {
                        let bytes = switch_slots.min(body.consts.len()) * size_of::<Value>();
                        stats.consts.used = stats.consts.used.saturating_sub(bytes);
                        stats.consts.reserved = stats.consts.reserved.saturating_sub(bytes);
                        stats.switches.add(bytes, bytes, switch_tables, 0);
                    }
                    let fixed = size_of::<Chunk>() + size_of::<ChunkBody>();
                    let used = fixed
                        + body.code.len() * size_of::<u32>()
                        + body.consts.len() * size_of::<Value>()
                        + body.ics.len() * size_of::<InlineCache>()
                        + body.ic_atoms.len() * size_of::<Atom>()
                        + body.pics.len() * size_of::<super::PicTable>()
                        + body.upvalues.len() * size_of::<UpvalueDesc>()
                        + cold_used
                        + span_bytes;
                    let reserved = size_of::<Chunk>() + body.bytes();
                    stats.add_function(body.code.len(), used, reserved);
                }
                ChunkStorage::Swapped(meta) => {
                    stats.evicted += 1;
                    let bytes = meta.bytes();
                    let allocs = 1
                        + usize::from(!meta.roots.is_empty())
                        + usize::from(!meta.atoms.is_empty())
                        + usize::from(!meta.children.is_empty());
                    stats.swapped.add(bytes, bytes, 1, allocs);
                }
                ChunkStorage::Freed(_) => stats.freed += 1,
                ChunkStorage::Lazy(_) => stats.stubs += 1,
            }
        }
    }

    /// Creates an empty chunk arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a resident `ChunkBody` and returns its `ChunkId`.
    pub fn push(&mut self, body: ChunkBody) -> ChunkId {
        self.push_with_text(body, Span::default())
    }

    pub(crate) fn push_with_text(&mut self, body: ChunkBody, text_span: Span) -> ChunkId {
        self.push_chunk(Chunk::resident(body), text_span)
    }

    pub(crate) fn push_lazy_with_text(&mut self, lazy_id: u32, text_span: Span) -> ChunkId {
        self.push_chunk(Chunk::lazy(lazy_id), text_span)
    }

    fn push_chunk(&mut self, chunk: Chunk, text_span: Span) -> ChunkId {
        self.body_bytes += chunk.bytes();
        let id = self.upcoming(0);
        self.free.pop();
        match self.chunks.get_mut(id.index()) {
            Some(place) => *place = chunk,
            None => push_chunk_slot(&mut self.chunks, chunk),
        }
        self.recent.push(id);
        if is_function_text(text_span) {
            self.pending_text.push((id, text_span));
        }
        #[cfg(test)]
        {
            self.compiled = self.compiled.wrapping_add(1);
        }
        id
    }

    pub(crate) fn set_text_span(&mut self, id: ChunkId, span: Span) {
        let found = self
            .pending_text
            .iter_mut()
            .rev()
            .find(|(pending, _)| *pending == id);
        if let Some((_, pending)) = found {
            *pending = span;
        } else if is_function_text(span) {
            self.pending_text.push((id, span));
        }
    }

    pub(crate) fn shift_text_spans<E>(
        &mut self,
        mark: ChunkMark,
        mut shift: impl FnMut(Span) -> Result<Span, E>,
    ) -> Result<(), E> {
        let len = self.pending_text.len();
        for at in mark.1.min(len)..len {
            let span = self.pending_text[at].1;
            if span.start != span.end {
                let moved = shift(span)?;
                self.pending_text[at].1 = moved;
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

    #[inline(always)]
    pub(crate) fn evictions(&self) -> u32 {
        self.evictions
    }

    pub(crate) fn note_eviction(&mut self) {
        self.evictions = self.evictions.wrapping_add(1);
    }

    pub fn mark(&self) -> ChunkMark {
        ChunkMark(self.recent.len(), self.pending_text.len())
    }

    pub(crate) fn since(&self, mark: ChunkMark) -> &[ChunkId] {
        self.recent.get(mark.0..).unwrap_or(&[])
    }

    pub(crate) fn update_since(&mut self, mark: ChunkMark, mut update: impl FnMut(&mut Chunk)) {
        for id in self.recent.get(mark.0..).unwrap_or(&[]) {
            if let Some(chunk) = self.chunks.get_mut(id.index()) {
                update(chunk);
            }
        }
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
        self.pending_text.truncate(mark.1);
    }

    fn give_back(&mut self, id: ChunkId) {
        if id.index() + 1 == self.chunks.len() {
            self.chunks.pop();
        } else if let Some(place) = self.chunks.get_mut(id.index()) {
            *place = Chunk::with_storage(ChunkStorage::Freed(Atom::INVALID));
            self.free.push(id);
        }
    }

    /// Frees the code that a full collection did not reach, and returns how many chunks it was.
    /// Those that a stack trace mentions only keep their name, their URL and the script, in which
    /// the trace still has to count lines.
    pub(crate) fn sweep(&mut self, reached: &ReachedCode, lazy: &mut LazyStore) -> usize {
        self.free.clear();
        // This is only needed while something is being compiled, and it never is during a
        // collection. The first compilation of a page would leave a lot of memory in it.
        self.constants_are_marked();
        self.body_bytes = reached.bytes();
        let mut freed = 0;
        reached.each_unreached(self.chunks.len(), |id| {
            let is_named = reached.is_named(id);
            freed += usize::from(self.strip(id, is_named, lazy));
            if !is_named {
                self.give_back(id);
            }
        });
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
    fn trim(&mut self) {
        trim_list(&mut self.chunks);
        trim_list(&mut self.free);
        trim_list(&mut self.held);
        trim_list(&mut self.unwanted);
        trim_list(&mut self.counted_texts);
        trim_list(&mut self.pending_text);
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
            + self.pending_text.capacity() * size_of::<(ChunkId, Span)>()
    }

    /// Drops everything but what a stack trace needs, and returns whether there was more.
    /// The entry of a function that was never called goes with its stub.
    fn strip(&mut self, id: ChunkId, is_named: bool, lazy: &mut LazyStore) -> bool {
        let Some(chunk) = self.get_mut(id) else {
            return false;
        };
        let name = match &chunk.storage {
            ChunkStorage::Lazy(lazy_id) => lazy
                .entry(*lazy_id)
                .map_or(Atom::INVALID, |entry| entry.name),
            _ => chunk.name(),
        };
        let _text = chunk.text.take_if(|_| !is_named);
        chunk.prologue = None;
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
    pub(crate) fn add_source(&mut self, mark: ChunkMark, source: &SourceText) {
        let holders = Arc::strong_count(source);
        self.set_source_text(mark, source);
        if Arc::strong_count(source) > holders {
            self.text_bytes += source.len();
            self.counted_texts
                .push((Arc::downgrade(source), source.len()));
        }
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
        self.pending_text = Vec::new();
    }

    /// Marks the chunks added after `mark` as engine code that a page needed only now.
    /// Like all code of the page, it goes when its last function does.
    pub(crate) fn mark_late_builtins(&mut self, mark: ChunkMark) {
        self.update_since(mark, |chunk| chunk.is_late_builtin = true);
    }

    pub(crate) fn is_builtin(&self, id: ChunkId) -> bool {
        id.index() < self.builtin_len || self.get(id).is_some_and(|chunk| chunk.is_late_builtin)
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
            if self.pending_text.last().is_some_and(|&(id, _)| id == root) {
                self.pending_text.pop();
            }
            self.give_back(root);
            if let Some(stub) = self.get_mut(target) {
                let inferred = stub.as_resident().map(|body| body.inferred_name);
                stub.storage = storage;
                if let (Some(name), Some(body)) = (inferred, stub.as_resident_mut()) {
                    body.inferred_name = name;
                }
                // The stub had fewer registers.
                // Whatever a call wants to know is worked out again.
                stub.entry = Entry::default();
            }
            self.renew_constants(target);
            // Cached getter targets never name a stub, so replacing one keeps their bodies
            // and entries valid; only eviction and sweep invalidate cached code.
        }
        if let Some(body) = self.get_mut(target).and_then(|c| c.as_resident_mut()) {
            body.flags.0 |= ChunkFlags::HAS_RUN;
        }
        true
    }

    /// Assigns `url` to every chunk that was added after `mark`.
    pub fn set_source_url(&mut self, mark: ChunkMark, url: impl Into<Arc<str>>) {
        let url = url.into();
        self.update_since(mark, |chunk| chunk.source_url = Some(Arc::clone(&url)));
    }

    /// Returns a shared reference to `id`.
    #[inline]
    pub fn get(&self, id: ChunkId) -> Option<&Chunk> {
        self.chunks.get(id.index())
    }

    /// Returns a mutable reference to `id`.
    #[inline]
    pub fn get_mut(&mut self, id: ChunkId) -> Option<&mut Chunk> {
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

    pub(crate) fn resident_mut(&mut self) -> impl Iterator<Item = &mut ChunkBody> {
        self.chunks.iter_mut().filter_map(Chunk::as_resident_mut)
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

    /// Aggregates resident bytecode and metadata counters across all chunks.
    pub fn code_stats(&self) -> (usize, usize, usize, usize, usize, usize, usize, usize) {
        let mut blocks_run = 0usize;
        let mut source_bytes = 0usize;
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
            if body.source_span.end != u32::MAX {
                source_bytes +=
                    body.source_span.end.saturating_sub(body.source_span.start) as usize;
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
                    .sum::<usize>();
        }
        (
            self.used_len(),
            blocks_run,
            source_bytes,
            packed_bytes,
            expanded_bytes,
            ic_bytes,
            source_map_bytes,
            other_bytes,
        )
    }
}

#[cfg(test)]
#[path = "arena_tests.rs"]
mod tests;
