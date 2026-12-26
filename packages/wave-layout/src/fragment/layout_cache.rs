// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout that the last pass gave to each box, for the next pass to reuse. Every box has a slot
//! of its own, so a page of any size keeps all of its layouts.

use rustc_hash::FxHashSet;

use crate::fc::inline::{PreparedInlines, QuickState};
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
            let mut any = false;
            for entry in chunk.iter_mut() {
                let Some(id) = entry.prev_frag_id else {
                    continue;
                };
                #[cfg(test)]
                crate::fragment_visits::visit_some(Some(id));
                let id = new_id(id);
                entry.prev_frag_id = id;
                any |= id.is_some();
            }
            if !any {
                *chunk = Vec::new();
            }
        }
        while self.chunks.last().is_some_and(|chunk| chunk.is_empty()) {
            self.chunks.pop();
        }
        if self.chunks.is_empty() {
            self.chunks = Vec::new();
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
    /// The boxes that a trial layout copied from the last pass, with the hash of the constraints.
    /// Nothing is noted for the texts in them.
    trial_copies: Vec<(BoxId, u64)>,
    is_open: bool,
    pub(crate) measures: MeasureCache,
    pub(crate) prepared: PreparedInlines,
    pub(crate) quick: QuickState,
}

impl LayoutCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The layout that the last pass gave to a box for the same constraints. A box that this pass
    /// laid out already has none, because it only comes back after something around it moved.
    pub fn lookup(&self, box_id: BoxId, constraint_hash: u64) -> Option<LayoutCacheEntry> {
        if self.current.get(box_id).is_some() {
            return None;
        }
        let entry = self.last.get(box_id)?;
        (entry.constraint_hash == constraint_hash).then_some(*entry)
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
            self.trial_copies = Vec::new();
        }
        self.quick.begin_pass();
        self.is_open = true;
    }

    /// End a layout pass: give copied fragments their new ids, and drop the layouts that the next
    /// pass cannot use. They have no fragment in the new tree.
    pub(crate) fn finish_pass(&mut self, copy_of: impl Fn(FragmentId) -> Option<FragmentId>) {
        self.measures.finish_pass(self.laid_out.len());
        self.is_open = false;
        self.last.rename_fragments(copy_of);
        let laid_out = std::mem::take(&mut self.laid_out);
        let mut current = std::mem::take(&mut self.current);
        if self.last.has_chunks() {
            for box_id in laid_out {
                self.keep_layout(box_id, current.take(box_id));
            }
        } else {
            self.last = current;
        }
        // A trial that came to the layout on the page has read nothing else than what that has.
        // For any other one, nobody knows what it read of the texts in the box.
        for (box_id, hash) in std::mem::take(&mut self.trial_copies) {
            let entry = self.last.get(box_id);
            if entry.is_none_or(|entry| entry.constraint_hash != hash) {
                self.measures.lose_requests(box_id);
            }
        }
        self.quick.end_pass();
        self.quick.retain(|id| self.last.get(id).is_some());
    }

    /// Take over a layout of this pass. If the box was copied first and laid out later, the copy
    /// was read too, and nothing is noted for the texts in it.
    fn keep_layout(&mut self, box_id: BoxId, entry: Option<LayoutCacheEntry>) {
        let Some(entry) = entry else {
            return;
        };
        let copied = self.last.get(box_id);
        if copied.is_some_and(|copied| copied.constraint_hash != entry.constraint_hash) {
            self.measures.lose_requests(box_id);
        }
        self.last.put(box_id, entry);
    }

    pub(crate) fn note_trial_copy(&mut self, box_id: Option<BoxId>, hash: u64) {
        self.trial_copies.extend(box_id.map(|id| (id, hash)));
    }

    /// The fragments of the layouts since `mark`. A box that was laid out twice has the last one,
    /// and the first was noted when that came.
    pub(crate) fn fragments_since(&self, mark: usize) -> Vec<FragmentId> {
        let boxes = self.laid_out.get(mark..).unwrap_or(&[]).iter();
        let entries = boxes.filter_map(|&box_id| self.current.get(box_id));
        entries.filter_map(|entry| entry.prev_frag_id).collect()
    }

    /// The fragment that this pass made of a box for other constraints than these. A box that comes
    /// back like that gets another layout, but the first one was read.
    pub(crate) fn other_fragment(&self, box_id: BoxId, hash: u64) -> Option<FragmentId> {
        let entry = self.current.get(box_id)?;
        entry.prev_frag_id.filter(|_| entry.constraint_hash != hash)
    }

    /// The layout of a box on the page, if it is the one with this fragment.
    /// Lines that came later are in another fragment, and that one has no layout here.
    pub(crate) fn layout_of(&self, box_id: BoxId, id: FragmentId) -> Option<&LayoutCacheEntry> {
        let entry = self.last.get(box_id)?;
        (entry.prev_frag_id == Some(id)).then_some(entry)
    }

    /// The flags of the layout that a box got since the last pass, if it got one that the next pass
    /// can use.
    pub(crate) fn new_flags(&self, box_id: BoxId) -> Option<u32> {
        self.current.get(box_id).map(|entry| entry.flags)
    }

    /// Take over the layouts that were made without a pass. All others stay as they are, because
    /// their fragments are still in the tree.
    pub(crate) fn keep_new_layouts(&mut self) {
        for box_id in std::mem::take(&mut self.laid_out) {
            let entry = self.current.take(box_id);
            self.keep_layout(box_id, entry);
        }
        self.current = LayoutTable::default();
        self.trial_copies.clear();
    }

    /// Drop the layouts of the last pass, keeping what was measured and prepared. A width change
    /// gives width-dependent boxes new constraints and frees their old fragments with them.
    pub(crate) fn drop_layouts(&mut self) {
        self.last = LayoutTable::default();
        self.current = LayoutTable::default();
        self.laid_out = Vec::new();
        self.trial_copies = Vec::new();
    }

    /// Keep a layout for other constraints, which come to the same.
    /// The caller has to know that nothing in the box reads the difference.
    pub(crate) fn rekey_layout(&mut self, box_id: BoxId, constraint_hash: u64) {
        self.change_layout(box_id, |entry| entry.constraint_hash = constraint_hash);
    }

    pub(crate) fn resize_layout(&mut self, box_id: BoxId, width: f32, height: f32) {
        self.change_layout(box_id, |entry| {
            entry.width = width;
            entry.height = height;
        });
    }

    /// Note what a new box means for the layouts around it, which stay. A pass that reuses one of
    /// them goes by the flags, and does not look for the box.
    pub(crate) fn add_flags(&mut self, box_id: BoxId, flags: u32) {
        self.change_layout(box_id, |entry| entry.flags |= flags);
    }

    fn change_layout(&mut self, box_id: BoxId, change: impl FnOnce(&mut LayoutCacheEntry)) {
        if let Some(mut entry) = self.last.take(box_id) {
            change(&mut entry);
            self.last.put(box_id, entry);
        }
    }

    /// Drop the layout of a box, but keep what was measured of it.
    /// Its fragment is gone, and its content is the same.
    pub(crate) fn forget_layout(&mut self, box_id: BoxId) {
        self.quick.forget(box_id);
        self.last.take(box_id);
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
            self.quick.forget(box_id);
        }
    }

    /// Drop the prepared inline content and stale measurements, keeping the layouts in place.
    /// An identity remap would copy every table for nothing.
    pub(crate) fn drop_prepared(&mut self) {
        self.measures.drop_stale();
        self.prepared = PreparedInlines::default();
        self.quick.begin_pass();
    }

    /// Move the layouts of boxes to their new ids and drop the others. The ids are places in the
    /// table, so nothing is searched or hashed.
    pub(crate) fn keep_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        self.measures.keep_boxes(&new_id);
        self.prepared = PreparedInlines::default();
        self.quick.keep_boxes(&new_id);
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
        self.quick.forget(box_id);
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
