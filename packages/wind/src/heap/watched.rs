// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tracks host wrappers so dead ones are reported to the embedder before a lazy sweep returns.
//! Dead external typed-array views are read directly from `Heap::external` and released together.

use super::{Heap, ObjHeader};
use crate::value::ObjectId;

#[derive(Clone, Debug, Default)]
pub(crate) struct Watched {
    pub(crate) ids: Vec<ObjectId>,
    old: usize,
}

impl Heap {
    pub(crate) fn watch_wrapper(&mut self, id: ObjectId) {
        self.external.add_wrapper();
        self.phases.watched.ids.push(id);
    }

    pub(crate) fn prune_watched(&mut self, full: bool) {
        let first = if full { 0 } else { self.phases.watched.old };
        let mut kept = first;
        for at in first..self.phases.watched.ids.len() {
            let id = self.phases.watched.ids[at];
            if self.marks.contains(id.raw()) {
                self.phases.watched.ids[kept] = id;
                kept += 1;
            }
        }
        self.phases.watched.ids.truncate(kept);
        self.phases.watched.old = kept;
    }

    pub(crate) fn release_watched_full(
        &mut self,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) -> usize {
        let before = self.freed_count;
        let mut watched = core::mem::take(&mut self.phases.watched);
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
        self.phases.watched = watched;
        for id in self.external.dead_view_objects(&self.marks) {
            self.free_early(id, dispose);
        }
        (self.freed_count - before) as usize
    }
}
