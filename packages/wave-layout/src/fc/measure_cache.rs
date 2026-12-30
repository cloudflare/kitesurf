// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Intrinsic sizes and trial layouts of boxes, kept across passes while the box stays clean.

mod requests;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::Document;

use super::probe::Probed;
use crate::box_tree::BoxTree;
use crate::context::ConstraintSpace;
use crate::fragment::ChunkedMap;
use crate::geometry::IntrinsicSizes;
use crate::BoxId;
use requests::{Marks, Requests};
pub(crate) use requests::{Question, Request};

/// Most probe answers kept for one box. A box that many constraints reach cannot hold them all.
pub(crate) const MAX_PROBE_ENTRIES_PER_BOX: usize = 8;

/// Intrinsic sizes and trial layouts of boxes, kept across passes while the box stays clean.
#[derive(Debug, Default)]
pub(crate) struct MeasureCache {
    pass: u32,
    /// By box index: the first pass whose measurements of that box still hold.
    valid_from: Vec<u32>,
    intrinsic: StampMap<IntrinsicSizes>,
    probed: StampMap<u32>,
    probed_values: ProbedPool,
    requests: Requests,
    open_trials: Marks, // Boxes that were as high as their content in a trial layout.
    probed_boxes: Marks,
    /// Entry count after the last prune, to prune again only once it has doubled.
    kept: usize,
    #[cfg(test)]
    pub(crate) misses: u32,
}

#[derive(Clone, Debug)]
struct Stamped<T> {
    value: T,
    measured: u32,
    used: u32,
}

/// Measurements of one kind, keyed by box and constraint hash. The common single measurement
/// sits in the map, and the few boxes with more keep the rest beside it.
#[derive(Debug, Default)]
struct StampMap<T> {
    entries: ChunkedMap<(u64, Stamped<T>), BoxId>,
    extra: FxHashMap<BoxId, Vec<(u64, Stamped<T>)>>,
}

impl<T: Copy> StampMap<T> {
    fn get(&mut self, box_id: BoxId, hash: u64, pass: u32, valid_from: &[u32]) -> Option<T> {
        let from = valid_from_at(valid_from, box_id);
        let first = self.entries.get_mut(box_id)?;
        if first.0 == hash {
            if first.1.measured < from {
                return None;
            }
            first.1.used = pass;
            return Some(first.1.value);
        }
        let list = self.extra.get_mut(&box_id)?;
        let (_, entry) = list.iter_mut().find(|(known, _)| *known == hash)?;
        if entry.measured < from {
            return None;
        }
        entry.used = pass;
        Some(entry.value)
    }

    fn insert(&mut self, box_id: BoxId, hash: u64, value: T, pass: u32) -> bool {
        let stamped = Stamped {
            value,
            measured: pass,
            used: pass,
        };
        if let Some(first) = self.entries.get_mut(box_id) {
            if first.0 == hash {
                first.1 = stamped;
                return false;
            }
        } else {
            self.entries.insert(box_id, (hash, stamped));
            return true;
        }
        let list = self.extra.entry(box_id).or_default();
        if let Some((_, entry)) = list.iter_mut().find(|(known, _)| *known == hash) {
            *entry = stamped;
            return false;
        }
        list.push((hash, stamped));
        true
    }

    fn take(&mut self, box_id: BoxId, hash: u64, valid_from: &[u32]) -> Option<T> {
        let first_hash = self.entries.get(box_id)?.0;
        let from = valid_from_at(valid_from, box_id);
        if first_hash == hash {
            let (_, entry) = self.entries.remove(box_id).expect("the box has an answer");
            if let Some(list) = self.extra.get_mut(&box_id) {
                if !list.is_empty() {
                    let next = list.remove(0);
                    self.entries.insert(box_id, next);
                }
                if list.is_empty() {
                    self.extra.remove(&box_id);
                }
            }
            return (entry.measured >= from).then_some(entry.value);
        }
        let list = self.extra.get_mut(&box_id)?;
        let at = list.iter().position(|(known, _)| *known == hash)?;
        let (_, entry) = list.remove(at);
        let is_empty = list.is_empty();
        if is_empty {
            self.extra.remove(&box_id);
        }
        (entry.measured >= from).then_some(entry.value)
    }

    fn remove_box(&mut self, box_id: BoxId) {
        self.entries.remove(box_id);
        self.extra.remove(&box_id);
    }

    fn len(&self) -> usize {
        self.entries.len() + self.extra.values().map(Vec::len).sum::<usize>()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Keep the measurements that keep accepts, dropping a box that loses its last one.
    fn retain_measurements(&mut self, mut keep: impl FnMut(BoxId, &Stamped<T>) -> bool) {
        self.entries.retain(|box_id, first| {
            let Some(list) = self.extra.get_mut(&box_id) else {
                return keep(box_id, &first.1);
            };
            list.retain(|(_, entry)| keep(box_id, entry));
            if keep(box_id, &first.1) {
                return true;
            }
            if list.is_empty() {
                return false;
            }
            *first = list.remove(0);
            true
        });
        self.extra
            .retain(|box_id, list| !list.is_empty() && self.entries.contains_key(*box_id));
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut Stamped<T>> {
        let Self { entries, extra } = self;
        entries.iter_mut().map(|(_, (_, entry))| entry).chain(
            extra
                .values_mut()
                .flat_map(|list| list.iter_mut().map(|(_, entry)| entry)),
        )
    }

    fn prune(&mut self, pass: u32, valid_from: &[u32]) {
        self.retain_measurements(|box_id, entry| {
            entry.used + 1 >= pass && entry.measured >= valid_from_at(valid_from, box_id)
        });
    }

    fn keep_boxes(&mut self, new_id: &impl Fn(BoxId) -> Option<BoxId>, valid_from: &[u32]) {
        self.retain_measurements(|box_id, entry| {
            entry.measured >= valid_from_at(valid_from, box_id)
        });
        self.entries.rename(|box_id| new_id(box_id));
        for (box_id, list) in std::mem::take(&mut self.extra) {
            if let Some(kept) = new_id(box_id) {
                self.extra.insert(kept, list);
            }
        }
    }

    /// Drop the entries whose box was invalidated since they were made, without copying the map.
    fn drop_stale(&mut self, valid_from: &[u32]) {
        self.retain_measurements(|box_id, entry| {
            entry.measured >= valid_from_at(valid_from, box_id)
        });
    }

    fn shrink(&mut self) {
        for list in self.extra.values_mut() {
            if list.capacity() > list.len() {
                list.shrink_to_fit();
            }
        }
    }
}

/// One copy of each distinct probe result, so the map keeps only a slot index per box.
#[derive(Clone, Debug, Default)]
struct ProbedPool {
    values: Vec<Probed>,
    index: FxHashMap<u64, SmallVec<[u32; 1]>>,
}

impl ProbedPool {
    fn intern(&mut self, value: Probed) -> u32 {
        let hash = value.bits_hash();
        if let Some(bucket) = self.index.get(&hash) {
            for &at in bucket {
                if self
                    .values
                    .get(at as usize)
                    .is_some_and(|known| known.same_bits(&value))
                {
                    return at;
                }
            }
        }
        let at = u32::try_from(self.values.len()).unwrap_or(u32::MAX);
        self.values.push(value);
        self.index.entry(hash).or_default().push(at);
        at
    }

    fn get(&self, at: u32) -> Probed {
        self.values.get(at as usize).copied().unwrap_or_default()
    }
}

fn valid_from_at(valid_from: &[u32], box_id: BoxId) -> u32 {
    valid_from
        .get(box_id.index() as usize)
        .copied()
        .unwrap_or(0)
}

impl MeasureCache {
    pub(crate) fn get_intrinsic(&mut self, box_id: BoxId, hash: u64) -> Option<IntrinsicSizes> {
        self.intrinsic
            .get(box_id, hash, self.pass, &self.valid_from)
    }

    pub(crate) fn insert_intrinsic(&mut self, box_id: BoxId, hash: u64, value: IntrinsicSizes) {
        if valid_from_at(&self.valid_from, box_id) > self.pass {
            return;
        }
        self.intrinsic.insert(box_id, hash, value, self.pass);
    }

    pub(crate) fn get_probed(&mut self, box_id: BoxId, hash: u64) -> Option<Probed> {
        let pass = self.pass;
        if valid_from_at(&self.valid_from, box_id) <= pass {
            self.probed_boxes.set(box_id);
        }
        let at = self.probed.get(box_id, hash, pass, &self.valid_from)?;
        Some(self.probed_values.get(at))
    }

    pub(crate) fn insert_probed(&mut self, box_id: BoxId, hash: u64, value: Probed) {
        if valid_from_at(&self.valid_from, box_id) > self.pass {
            return;
        }
        let entries = self.probed.entries.get(box_id);
        let count = entries.is_some() as usize + self.probed.extra.get(&box_id).map_or(0, Vec::len);
        let has = entries.is_some_and(|first| first.0 == hash)
            || self
                .probed
                .extra
                .get(&box_id)
                .is_some_and(|list| list.iter().any(|(known, _)| *known == hash));
        if count >= MAX_PROBE_ENTRIES_PER_BOX && !has {
            return;
        }
        let at = self.probed_values.intern(value);
        self.probed.insert(box_id, hash, at, self.pass);
    }

    /// Drop the measurements and trial answers of a box whose fragments were freed.
    pub(crate) fn drop_box(&mut self, box_id: BoxId) {
        self.intrinsic.remove_box(box_id);
        self.probed.remove_box(box_id);
    }

    /// Take out an answer, so that the next one is a new one. It can be gone, because answers that
    /// nobody asked for lately are dropped.
    pub(crate) fn take_intrinsic(&mut self, box_id: BoxId, hash: u64) -> Option<IntrinsicSizes> {
        self.intrinsic.take(box_id, hash, &self.valid_from)
    }

    pub(crate) fn note(&mut self, box_id: BoxId, question: Question, space: &ConstraintSpace) {
        if valid_from_at(&self.valid_from, box_id) > self.pass {
            return;
        }
        self.requests.note(box_id, question, space);
    }

    /// Tell that something was read of a box without a note of what it was. An edit in it cannot
    /// know then whether that is still the same.
    pub(crate) fn lose_requests(&mut self, box_id: BoxId) {
        self.requests.lose(box_id);
    }

    pub(crate) fn has_lost_requests(&self, box_id: BoxId) -> bool {
        self.requests.has_lost(box_id)
    }

    /// Tell that a trial layout read a height that follows from what is in the box. If that
    /// changes, whatever the trial was for can change too.
    pub(crate) fn note_open_trial(&mut self, box_id: BoxId) {
        if valid_from_at(&self.valid_from, box_id) <= self.pass {
            self.open_trials.set(box_id);
        }
    }

    pub(crate) fn has_open_trial(&self, box_id: BoxId) -> bool {
        self.open_trials.is_set(box_id)
    }

    /// Whether a container read a trial layout of the box itself, and not only of one around it.
    /// The result is in the cache for as long as the box is clean.
    pub(crate) fn was_probed(&self, box_id: BoxId) -> bool {
        self.probed_boxes.is_set(box_id)
    }
    #[cfg(test)]
    pub(crate) fn has_box_answers(&self, box_id: BoxId) -> bool {
        self.intrinsic.entries.contains_key(box_id) || self.probed.entries.contains_key(box_id)
    }

    pub(crate) fn requests_of(&self, box_id: BoxId) -> Vec<Request> {
        self.requests.of(box_id)
    }

    pub(crate) fn invalidate(&mut self, box_id: BoxId) {
        // A box can get another opacity without a pass, and then nobody asks about it again.
        // What was not known about it before that still is not.
        self.requests.drop_box(box_id);
        let index = box_id.index() as usize;
        if self.valid_from.len() <= index {
            self.valid_from.resize(index + 1, 0);
        }
        self.valid_from[index] = self.pass + 1;
    }

    /// Drop the measurements of boxes that were invalidated since, keeping the maps in place.
    pub(crate) fn drop_stale(&mut self) {
        let valid_from = std::mem::take(&mut self.valid_from);
        self.intrinsic.drop_stale(&valid_from);
        self.probed.drop_stale(&valid_from);
        self.intrinsic.shrink();
        self.probed.shrink();
    }

    /// Move the measurements of boxes to their new ids and drop the others.
    pub(crate) fn keep_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        let valid_from = std::mem::take(&mut self.valid_from);
        self.requests.keep_boxes(&new_id);
        self.open_trials.keep_boxes(&new_id);
        self.probed_boxes.keep_boxes(&new_id);
        self.intrinsic.keep_boxes(&new_id, &valid_from);
        self.probed.keep_boxes(&new_id, &valid_from);
    }

    pub(crate) fn pass(&self) -> u32 {
        self.pass
    }

    /// Whether what was derived from the content of `box_id` in pass `measured` still holds.
    pub(crate) fn holds(&self, box_id: BoxId, measured: u32) -> bool {
        measured >= valid_from_at(&self.valid_from, box_id)
    }

    /// Drop stale requests, give back map and pool room, and shrink maps that grew for old entries.
    /// This reads all of them, so a pass that laid out only a few boxes leaves it to a later one.
    pub(crate) fn finish_pass(&mut self, laid_out: usize) {
        if laid_out < self.requests.len() / 4 {
            return;
        }
        self.requests.finish_pass();
        self.shrink_probed_values();
        self.intrinsic.shrink();
        self.probed.shrink();
    }

    fn shrink_probed_values(&mut self) {
        if self.probed_values.values.len() <= 2 * self.probed.len() + 64 {
            return;
        }
        let mut pool = ProbedPool::default();
        let old = &self.probed_values;
        for entry in self.probed.values_mut() {
            entry.value = pool.intern(old.get(entry.value));
        }
        self.probed_values = pool;
    }

    /// `is_shared` says that something outside this cache relies on [`Self::holds`].
    pub(crate) fn begin_pass(&mut self, boxes: &BoxTree, doc: &Document, is_shared: bool) {
        self.pass += 1;
        let has_answers = !self.intrinsic.is_empty() || !self.probed.is_empty();
        if !is_shared && !has_answers && self.requests.is_empty() {
            self.valid_from.clear();
            return;
        }
        if let Some(root) = boxes.root() {
            self.mark_dirty(boxes, doc, root);
        }
        self.prune();
    }

    fn mark_dirty(&mut self, boxes: &BoxTree, doc: &Document, root: BoxId) {
        let mut stack = vec![(root, false)];
        while let Some((box_id, parent_invalid)) = stack.pop() {
            let node_id = boxes.get(box_id).and_then(|node| node.node_id);
            let dirty = parent_invalid || node_id.is_some_and(|n| doc.is_layout_dirty(n));
            let below = node_id.is_some_and(|n| doc.has_dirty_layout_descendants(n));
            if dirty || below {
                self.mark_valid(boxes, box_id);
            }
            if dirty || below || node_id.is_none() {
                for child in boxes.children(box_id) {
                    stack.push((child, dirty));
                }
            }
        }
    }

    /// `invalidate` has marked a restyled box already, but not the boxes around it. An anonymous
    /// one has no node that would tell, so the walk never stops at the box that it starts from.
    fn mark_valid(&mut self, boxes: &BoxTree, box_id: BoxId) {
        let pass = self.pass;
        let mut current = Some(box_id);
        while let Some(id) = current {
            let index = id.index() as usize;
            if self.valid_from.len() <= index {
                self.valid_from.resize(index + 1, 0);
            }
            if id != box_id && self.valid_from[index] == pass {
                break;
            }
            self.valid_from[index] = pass;
            self.requests.drop_box(id);
            self.requests.forget_lost(id);
            self.open_trials.clear(id);
            self.probed_boxes.clear(id);
            current = boxes.get(id).and_then(|node| node.parent);
        }
    }

    fn prune(&mut self) {
        let total = self.intrinsic.len() + self.probed.len();
        if total <= 2 * self.kept + 1024 {
            return;
        }
        let pass = self.pass;
        self.intrinsic.prune(pass, &self.valid_from);
        self.probed.prune(pass, &self.valid_from);
        self.kept = self.intrinsic.len() + self.probed.len();
    }
}

#[cfg(test)]
mod tests;
