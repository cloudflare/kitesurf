// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout that the last pass gave to each box, for the next pass to reuse. Every box has a slot
//! of its own, so a page of any size keeps all of its layouts.

use rustc_hash::FxHashSet;

use crate::fc::inline::PreparedInlines;
use crate::fc::measure_cache::MeasureCache;
use crate::{BoxId, FragmentId, LayoutCacheEntry};

/// Boxes in a chunk. One takes 6 KiB, which a small page can afford, and a large page never needs
/// several megabytes in one piece, or twice while they grow.
const CHUNK_LEN: usize = 256;

/// One layout for each box, by the index of the box. A slot without a fragment is vacant, and a
/// chunk of vacant slots has no memory.
#[derive(Debug, Default)]
struct LayoutTable {
    chunks: Vec<Vec<LayoutCacheEntry>>,
}

fn place_of(box_id: BoxId) -> (usize, usize) {
    let index = box_id.index() as usize;
    (index / CHUNK_LEN, index % CHUNK_LEN)
}

impl LayoutTable {
    fn get(&self, box_id: BoxId) -> Option<&LayoutCacheEntry> {
        let (chunk, slot) = place_of(box_id);
        let entry = self.chunks.get(chunk)?.get(slot)?;
        entry.prev_frag_id.is_some().then_some(entry)
    }

    fn put(&mut self, box_id: BoxId, entry: LayoutCacheEntry) {
        let (chunk, slot) = place_of(box_id);
        if chunk >= self.chunks.len() {
            self.chunks.resize_with(chunk + 1, Vec::new);
        }
        let chunk = &mut self.chunks[chunk];
        if chunk.is_empty() {
            *chunk = vec![LayoutCacheEntry::default(); CHUNK_LEN];
        }
        chunk[slot] = entry;
    }

    fn take(&mut self, box_id: BoxId) -> Option<LayoutCacheEntry> {
        let (chunk, slot) = place_of(box_id);
        let entry = std::mem::take(self.chunks.get_mut(chunk)?.get_mut(slot)?);
        entry.prev_frag_id.is_some().then_some(entry)
    }

    /// Give each layout the fragment that `new_id` returns for its own, and drop it if there is
    /// none. Chunks that lose their last layout give their memory back.
    fn rename_fragments(&mut self, new_id: impl Fn(FragmentId) -> Option<FragmentId>) {
        for chunk in &mut self.chunks {
            for entry in chunk.iter_mut() {
                entry.prev_frag_id = entry.prev_frag_id.and_then(&new_id);
            }
            if chunk.iter().all(|entry| entry.prev_frag_id.is_none()) {
                *chunk = Vec::new();
            }
        }
    }

    fn has_chunks(&self) -> bool {
        self.chunks.iter().any(|chunk| !chunk.is_empty())
    }

    /// Take all layouts out. Each chunk goes as soon as it was read, so moving them to another
    /// table does not need the memory of both.
    fn into_layouts(self) -> impl Iterator<Item = (BoxId, LayoutCacheEntry)> {
        let starts = (0u32..).step_by(CHUNK_LEN);
        starts
            .zip(self.chunks)
            .flat_map(|(start, chunk)| (start..).zip(chunk))
            .filter(|(_, entry)| entry.prev_frag_id.is_some())
            .filter_map(|(index, entry)| Some((BoxId::from_index(index)?, entry)))
    }
}

/// A pass reads the layouts of the last one and writes its own apart from them. A box can be laid
/// out in two ways before the second turns out to be the same as in the last pass.
#[derive(Debug, Default)]
pub struct LayoutCache {
    last: LayoutTable,
    current: LayoutTable,
    /// The boxes with a layout in `current`, in the order in which they got it. Without it, taking
    /// layouts back would need a walk over the whole table.
    laid_out: Vec<BoxId>,
    is_open: bool,
    pub(crate) measures: MeasureCache,
    pub(crate) prepared: PreparedInlines,
}

impl LayoutCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The layout that the last pass gave to a box for the same constraints. A box that this pass
    /// laid out already has none, because it only comes back after something around it moved.
    pub fn lookup(&self, box_id: BoxId, constraint_hash: u64) -> Option<LayoutCacheEntry> {
        let entry = self.last.get(box_id)?;
        let is_usable =
            entry.constraint_hash == constraint_hash && self.current.get(box_id).is_none();
        is_usable.then_some(*entry)
    }

    /// The fragment that the last pass made of a box, for any constraints. There is at most one,
    /// because every other layout of the box was a trial or was taken back.
    pub(crate) fn last_fragment(&self, box_id: BoxId) -> Option<FragmentId> {
        self.last.get(box_id)?.prev_frag_id
    }

    /// Start a layout pass. If the last one did not end, its layouts have fragments in a tree that
    /// nobody has any more.
    pub(crate) fn begin_pass(&mut self) {
        if self.is_open {
            self.last = LayoutTable::default();
            self.current = LayoutTable::default();
            self.laid_out = Vec::new();
        }
        self.is_open = true;
    }

    /// End a layout pass: give copied fragments their new ids, and drop the layouts that the next
    /// pass cannot use. They have no fragment in the new tree.
    pub(crate) fn finish_pass(&mut self, copy_of: impl Fn(FragmentId) -> Option<FragmentId>) {
        self.is_open = false;
        self.last.rename_fragments(copy_of);
        let laid_out = std::mem::take(&mut self.laid_out);
        let mut current = std::mem::take(&mut self.current);
        if !self.last.has_chunks() {
            self.last = current;
            return;
        }
        for box_id in laid_out {
            if let Some(entry) = current.take(box_id) {
                self.last.put(box_id, entry);
            }
        }
    }

    pub fn insert(&mut self, box_id: BoxId, entry: LayoutCacheEntry) {
        self.current.put(box_id, entry);
        self.laid_out.push(box_id);
    }

    pub(crate) fn mark(&self) -> usize {
        self.laid_out.len()
    }

    /// Forget the layouts since `mark`, whose fragments are being freed. Other boxes get the ids of
    /// those next, and the next pass would copy the wrong fragment.
    pub(crate) fn take_back(&mut self, mark: usize) {
        for box_id in self.laid_out.drain(mark..) {
            self.current.take(box_id);
        }
    }

    /// Move the layouts of boxes to their new ids and drop the others. The ids are places in the
    /// table, so nothing is searched or hashed.
    pub(crate) fn keep_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        self.measures.keep_boxes(&new_id);
        self.prepared = PreparedInlines::default();
        for (box_id, entry) in std::mem::take(&mut self.last).into_layouts() {
            if let Some(box_id) = new_id(box_id) {
                self.last.put(box_id, entry);
            }
        }
    }

    /// Drop the layouts whose fragments are gone. Their ids belong to other boxes next, and a reuse
    /// would copy one of those.
    pub(crate) fn forget_fragments(&mut self, freed: &FxHashSet<FragmentId>) {
        self.last
            .rename_fragments(|id| (!freed.contains(&id)).then_some(id));
    }

    pub fn invalidate_box(&mut self, box_id: BoxId) {
        self.measures.invalidate(box_id);
        self.last.take(box_id);
    }

    pub fn clear(&mut self) {
        *self = Self {
            is_open: self.is_open,
            ..Self::default()
        };
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        let entries = self.last.chunks.iter().flatten();
        entries.filter_map(|entry| entry.prev_frag_id).count()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests;
