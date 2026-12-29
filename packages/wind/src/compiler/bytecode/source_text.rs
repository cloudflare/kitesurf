// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source text recorded on chunks for `Function.prototype.toString` and stack traces.
//! Chunk slots index this shared table instead of cloning source arcs per function.

use alloc::sync::{Arc, Weak};
use alloc::boxed::Box;
use alloc::string::String;

use crate::collections::{FxHashMap, FxHashSet};

use crate::compiler::lazy_store::LazyStore;
use crate::error::Span;
use crate::value::ChunkId;

use super::{ChunkArena, ChunkBody, ChunkMark, ChunkStorage, Prologue, trim_list};

/// Shared immutable script source text. Wrapping `Box<str>` lets an owned `String` or
/// promoted `Box<str>` move its buffer straight into the `Arc` without copying.
pub type SourceText = Arc<Box<str>>;
pub(crate) type WeakSourceText = Weak<Box<str>>;

/// Wraps an owned `String` in `SourceText`, reusing its buffer in place when `len == cap`.
/// Avoids allocating a second copy and leaving a freed hole behind when scripts run.
#[inline]
pub fn source_text_from_string(source: String) -> SourceText {
    Arc::new(source.into_boxed_str())
}

/// Copies borrowed `source` once into `SourceText` for callers that only hold `&str`.
/// Shared chunks and lazy entries reference this single allocation without a second copy.
#[inline]
pub fn source_text_from_str(source: &str) -> SourceText {
    Arc::new(Box::<str>::from(source))
}

/// Script code without functions keeps a source up to this size for the lines in stacks. A
/// longer one is mostly data, which nothing else needs once it has run.
const MAX_LONE_SOURCE_BYTES: usize = 64 * 1024;

pub(super) const OVERFLOW_SOURCE_ID: u16 = u16::MAX;

/// One script's source text and URL, shared by all chunks of that script.
/// Slots are reused through `source_free` and swept when no chunk refers to them.
#[derive(Clone, Debug)]
pub(super) struct ChunkSource {
    pub(super) text: Option<SourceText>,
    pub(super) url: Option<Arc<str>>,
}

/// Rare per-chunk metadata kept out of the hot `Chunk` slots.
/// The table is dropped entirely once every collection in it is empty.
#[derive(Clone, Debug, Default)]
pub(super) struct ChunkArenaCold {
    pub(super) prologues: FxHashMap<ChunkId, Prologue>,
    pub(super) freed_sources: FxHashMap<ChunkId, u32>,
    pub(super) text_spans: FxHashMap<ChunkId, Span>,
    pub(super) overflow_sources: FxHashMap<ChunkId, u32>,
    pub(super) late_builtins: FxHashSet<ChunkId>,
    pub(super) anonymous_sources: FxHashSet<ChunkId>,
    pub(super) spare_rounds: FxHashMap<ChunkId, u8>,
}

impl ChunkArenaCold {
    pub(super) fn is_empty(&self) -> bool {
        self.prologues.is_empty()
            && self.freed_sources.is_empty()
            && self.text_spans.is_empty()
            && self.overflow_sources.is_empty()
            && self.late_builtins.is_empty()
            && self.anonymous_sources.is_empty()
            && self.spare_rounds.is_empty()
    }

    pub(super) fn strip_chunk(&mut self, id: ChunkId) {
        self.prologues.remove(&id);
        self.text_spans.remove(&id);
        self.overflow_sources.remove(&id);
        self.late_builtins.remove(&id);
        self.anonymous_sources.remove(&id);
        self.spare_rounds.remove(&id);
    }

    pub(super) fn remove_chunk(&mut self, id: ChunkId) -> bool {
        self.strip_chunk(id);
        self.freed_sources.remove(&id).is_some()
    }
}

impl ChunkArena {
    pub(super) fn cold_mut(&mut self) -> &mut ChunkArenaCold {
        self.cold.get_or_insert_with(Default::default)
    }

    pub(crate) fn clear_overflow_source(&mut self, id: ChunkId) {
        if let Some(cold) = self.cold.as_deref_mut() {
            cold.overflow_sources.remove(&id);
        }
    }

    pub(crate) fn source_id_of_body(&self, id: ChunkId, body: &ChunkBody) -> u32 {
        if body.source_id == 0 {
            return 0;
        }
        if body.source_id == OVERFLOW_SOURCE_ID {
            return self
                .cold
                .as_deref()
                .and_then(|cold| cold.overflow_sources.get(&id).copied())
                .unwrap_or(0);
        }
        u32::from(body.source_id)
    }

    pub(crate) fn source_id_of(&self, id: ChunkId) -> u32 {
        let Some(chunk) = self.get(id) else {
            return 0;
        };
        match &chunk.storage {
            ChunkStorage::Resident(body) => self.source_id_of_body(id, body),
            ChunkStorage::Swapped(meta) => meta.source_id,
            ChunkStorage::Freed(_) => self
                .cold
                .as_deref()
                .and_then(|cold| cold.freed_sources.get(&id).copied())
                .unwrap_or(0),
            ChunkStorage::Lazy(_) => 0,
        }
    }

    pub(crate) fn set_chunk_source_id(&mut self, id: ChunkId, sid: u32) {
        let Some(chunk) = self.get_mut(id) else {
            return;
        };
        let resident = match &mut chunk.storage {
            ChunkStorage::Resident(body) => {
                body.set_source_id(if sid < u32::from(OVERFLOW_SOURCE_ID) {
                    sid as u16
                } else {
                    OVERFLOW_SOURCE_ID
                });
                true
            }
            ChunkStorage::Swapped(meta) => {
                meta.source_id = sid;
                false
            }
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => return,
        };
        if !resident {
            return;
        }
        if sid < u32::from(OVERFLOW_SOURCE_ID) {
            if let Some(cold) = self.cold.as_deref_mut() {
                cold.overflow_sources.remove(&id);
            }
        } else {
            self.cold_mut().overflow_sources.insert(id, sid);
        }
    }

    pub(crate) fn set_since_source_id(&mut self, mark: ChunkMark, sid: u32) {
        let len = self.recent.len();
        for at in mark.0.min(len)..len {
            let id = self.recent[at];
            let resident = self
                .get(id)
                .is_some_and(|chunk| matches!(chunk.storage, ChunkStorage::Resident(_)));
            if resident {
                self.set_chunk_source_id(id, sid);
            }
        }
    }

    pub(crate) fn source_text_by_id(&self, sid: u32) -> Option<&SourceText> {
        if sid == 0 {
            return None;
        }
        self.sources.get(sid as usize - 1)?.as_ref()?.text.as_ref()
    }

    pub(crate) fn source_url_by_id(&self, sid: u32) -> Option<&Arc<str>> {
        if sid == 0 {
            return None;
        }
        self.sources.get(sid as usize - 1)?.as_ref()?.url.as_ref()
    }

    pub(crate) fn alloc_source(&mut self, text: Option<SourceText>, url: Option<Arc<str>>) -> u32 {
        let slot = ChunkSource { text, url };
        if let Some(sid) = self.source_free.pop() {
            self.sources[sid as usize - 1] = Some(slot);
            return sid;
        }
        self.sources.push(Some(slot));
        self.sources.len() as u32
    }

    #[optimize(size)]
    pub(crate) fn ensure_source(
        &mut self,
        cached_sid: u32,
        source: &SourceText,
        url: Option<&Arc<str>>,
    ) -> u32 {
        if cached_sid != 0
            && let Some(Some(existing)) = self.sources.get(cached_sid as usize - 1)
            && existing
                .text
                .as_ref()
                .is_some_and(|text| Arc::ptr_eq(text, source))
            && match (&existing.url, url) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
        {
            return cached_sid;
        }
        self.alloc_source(Some(Arc::clone(source)), url.cloned())
    }

    #[optimize(size)]
    pub(crate) fn set_source_text_id(&mut self, mark: ChunkMark, source: &SourceText) -> u32 {
        let has_functions = self.since(mark).iter().any(|&id| {
            self.text_span_override(id).is_some_and(is_function_text)
                || self.get(id).is_some_and(|chunk| match &chunk.storage {
                    ChunkStorage::Lazy(_) => true,
                    ChunkStorage::Resident(body) => is_function_text(body.source_span),
                    ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => false,
                })
        });
        if !has_functions && source.len() > MAX_LONE_SOURCE_BYTES {
            return 0;
        }
        let Some(first_res) = self.since(mark).iter().copied().find(|&id| {
            self.get(id)
                .is_some_and(|chunk| matches!(chunk.storage, ChunkStorage::Resident(_)))
        }) else {
            return 0;
        };
        let existing_sid = self.source_id_of(first_res);
        if existing_sid != 0
            && let Some(Some(slot)) = self.sources.get_mut(existing_sid as usize - 1)
            && slot.text.is_none()
        {
            slot.text = Some(Arc::clone(source));
            let len = self.recent.len();
            for at in mark.0.min(len)..len {
                let id = self.recent[at];
                let zero_resident = self.get(id).is_some_and(|chunk| {
                    matches!(chunk.storage, ChunkStorage::Resident(_))
                        && self.source_id_of_body(id, chunk.as_resident().expect("resident")) == 0
                });
                if zero_resident {
                    self.set_chunk_source_id(id, existing_sid);
                }
            }
            return existing_sid;
        }
        let sid = self.alloc_source(Some(Arc::clone(source)), None);
        self.set_since_source_id(mark, sid);
        sid
    }

    pub fn set_source_text(&mut self, mark: ChunkMark, source: &SourceText) {
        self.set_source_text_id(mark, source);
    }

    pub fn set_source_url(&mut self, mark: ChunkMark, url: impl Into<Arc<str>>) -> u32 {
        self.set_source_url_arc(mark, url.into())
    }

    #[optimize(size)]
    pub fn set_source_url_arc(&mut self, mark: ChunkMark, url: Arc<str>) -> u32 {
        let Some(first_res) = self.since(mark).iter().copied().find(|&id| {
            self.get(id)
                .is_some_and(|chunk| matches!(chunk.storage, ChunkStorage::Resident(_)))
        }) else {
            return 0;
        };
        let existing_sid = self.source_id_of(first_res);
        if existing_sid != 0
            && let Some(Some(slot)) = self.sources.get_mut(existing_sid as usize - 1)
        {
            slot.url = Some(url);
            return existing_sid;
        }
        let sid = self.alloc_source(None, Some(url));
        let len = self.recent.len();
        for at in mark.0.min(len)..len {
            let id = self.recent[at];
            let zero_resident = self.get(id).is_some_and(|chunk| {
                matches!(chunk.storage, ChunkStorage::Resident(_))
                    && self.source_id_of_body(id, chunk.as_resident().expect("resident")) == 0
            });
            if zero_resident {
                self.set_chunk_source_id(id, sid);
            }
        }
        sid
    }

    #[optimize(size)]
    #[inline(never)]
    pub(super) fn sweep_sources(&mut self) {
        if self.sources.is_empty() {
            return;
        }
        let mut used = crate::heap::bits::BitSet::with_len(self.sources.len());
        for index in 0..self.len() {
            let id = ChunkId::from_index(index);
            let Some(chunk) = self.get(id) else {
                continue;
            };
            match &chunk.storage {
                ChunkStorage::Resident(body) => {
                    if body.source_id != 0 && body.source_id != OVERFLOW_SOURCE_ID {
                        used.insert(u32::from(body.source_id) - 1);
                    }
                }
                ChunkStorage::Swapped(meta) => {
                    if meta.source_id != 0 {
                        used.insert(meta.source_id - 1);
                    }
                }
                ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => {}
            }
        }
        if let Some(cold) = self.cold.as_deref() {
            for &sid in cold
                .overflow_sources
                .values()
                .chain(cold.freed_sources.values())
            {
                if sid != 0 {
                    used.insert(sid - 1);
                }
            }
        }
        for (idx, slot) in self.sources.iter_mut().enumerate() {
            if slot.is_some() && !used.contains(idx as u32) {
                *slot = None;
                self.source_free.push(idx as u32 + 1);
            }
        }
        let len = self
            .sources
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |at| at + 1);
        self.sources.truncate(len);
        self.source_free
            .retain(|&sid| (sid as usize) <= self.sources.len());
        trim_list(&mut self.sources);
        trim_list(&mut self.source_free);
    }

    #[optimize(size)]
    pub fn source_text<'a>(&'a self, lazy: &'a LazyStore, id: ChunkId) -> Option<&'a str> {
        let chunk = self.get(id)?;
        let override_span = self.text_span_override(id);
        let (source, span) = match &chunk.storage {
            ChunkStorage::Resident(body) => {
                let span = override_span.unwrap_or(body.source_span);
                let source = self.source_text_by_id(self.source_id_of_body(id, body))?;
                (source, span)
            }
            ChunkStorage::Swapped(meta) => {
                let span = override_span.unwrap_or(meta.source_span);
                let source = self.source_text_by_id(meta.source_id)?;
                (source, span)
            }
            ChunkStorage::Lazy(lazy_id) => {
                let entry = lazy.entry(*lazy_id)?;
                let span = override_span.unwrap_or(Span::new(entry.source_start, entry.source_end));
                let script = lazy.script_of(*lazy_id, entry);
                let source = lazy.script_source_ref(script)?;
                (source, span)
            }
            ChunkStorage::Freed(_) => return None,
        };
        if !is_function_text(span) {
            return None;
        }
        source.get(span.start as usize..span.end as usize)
    }

    pub(crate) fn text_span_override(&self, id: ChunkId) -> Option<Span> {
        self.cold
            .as_deref()
            .and_then(|cold| cold.text_spans.get(&id).copied())
    }

    pub(crate) fn is_anonymous_source(&self, id: ChunkId) -> bool {
        self.cold
            .as_deref()
            .is_some_and(|cold| cold.anonymous_sources.contains(&id))
    }

    pub(crate) fn set_anonymous_source(&mut self, id: ChunkId) {
        self.cold_mut().anonymous_sources.insert(id);
    }

    pub(crate) fn prologue(&self, id: ChunkId) -> Option<Prologue> {
        self.cold
            .as_deref()
            .and_then(|cold| cold.prologues.get(&id).copied())
    }

    pub(crate) fn set_prologue(&mut self, id: ChunkId, prologue: Prologue) {
        self.cold_mut().prologues.insert(id, prologue);
    }

    pub(crate) fn set_spare_rounds(&mut self, id: ChunkId, rounds: u8) {
        self.cold_mut().spare_rounds.insert(id, rounds);
    }

    pub(crate) fn consume_spare_round(&mut self, id: ChunkId) -> bool {
        let Some(cold) = self.cold.as_deref_mut() else {
            return false;
        };
        let remaining = match cold.spare_rounds.get_mut(&id) {
            Some(rounds) if *rounds > 0 => {
                *rounds -= 1;
                Some(*rounds)
            }
            _ => None,
        };
        let Some(remaining) = remaining else {
            return false;
        };
        if remaining == 0 {
            cold.spare_rounds.remove(&id);
        }
        true
    }
}

pub(crate) fn is_function_text(span: Span) -> bool {
    span.end > span.start && span.end != u32::MAX
}

#[cfg(test)]
mod tests {
    #[test]
    fn sweeping_many_anonymous_functions_keeps_eval_and_frees_chunks() {
        let mut engine = crate::Engine::new().expect("engine");
        let sum = engine
            .eval_script(
                "(() => { let s = 0; \
                 for (let i = 0; i < 200; i++) { \
                   s += new Function('a', 'b', 'return a + b + ' + i)(1, 2); \
                 } return s; })()",
            )
            .expect("loop");
        assert_eq!(sum, "20500");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        assert_eq!(
            engine
                .eval_script("new Function('a', 'b', 'return a + b')(4, 5)")
                .expect("after gc"),
            "9",
        );
    }
}
