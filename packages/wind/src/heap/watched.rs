// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tracks host wrappers so dead ones are reported to the embedder before a lazy sweep returns.
//! Dead external typed-array views are read directly from `Heap::external` and released together.

use super::{Heap, ObjHeader, trim_list};
use crate::value::ObjectId;

// Host wrapper ids in allocation order, with `old` marking where the last collection stopped.
// Only full lazy sweeps need the whole list; young sweeps run synchronously anyway.
#[derive(Clone, Debug, Default)]
pub(crate) struct Watched {
    ids: Vec<ObjectId>,
    old: usize,
}

impl Watched {
    pub(crate) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(super) fn trim(&mut self) {
        trim_list(&mut self.ids);
    }

    #[cfg(test)]
    pub(super) fn capacity_bytes(&self) -> usize {
        self.ids.capacity() * size_of::<ObjectId>()
    }
}

impl Heap {
    pub(crate) fn watch(&mut self, id: ObjectId) {
        self.watched.ids.push(id);
    }

    pub(crate) fn watch_wrapper(&mut self, id: ObjectId) {
        self.external.add_wrapper();
        self.watch(id);
    }

    pub(crate) fn prune_watched(&mut self, full: bool) {
        if self.watched.is_empty() {
            return;
        }
        let first = if full { 0 } else { self.watched.old };
        let mut kept = first;
        for at in first..self.watched.ids.len() {
            let id = self.watched.ids[at];
            if self.marks.contains(id.raw()) {
                self.watched.ids[kept] = id;
                kept += 1;
            }
        }
        self.watched.ids.truncate(kept);
        self.watched.old = kept;
    }

    // Releases dead host wrappers and dead external views right after marking ends.
    // Returns the number of objects freed early so sweep stats stay accurate.
    pub(crate) fn release_watched_full(
        &mut self,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) -> usize {
        let before = self.freed_count;
        let mut watched = core::mem::take(&mut self.watched);
        if !watched.is_empty() {
            let mut kept = 0;
            for at in 0..watched.ids.len() {
                let id = watched.ids[at];
                if self.marks.contains(id.raw()) {
                    watched.ids[kept] = id;
                    kept += 1;
                } else {
                    self.free_early(id, dispose);
                }
            }
            watched.ids.truncate(kept);
            watched.old = kept;
        }
        self.watched = watched;
        for id in self.external.dead_view_objects(&self.marks) {
            self.free_early(id, dispose);
        }
        (self.freed_count - before) as usize
    }
}
