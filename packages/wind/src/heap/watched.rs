// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Objects that the embedder can find again without keeping them alive: wrappers of its objects,
//! and buffers and views whose bytes it has. It has to hear of a dead one before it can ask for it.

use super::{Heap, ObjHeader};
use crate::value::ObjectId;

/// Every such object, in the order in which they became one. A sweep in pieces reaches a dead one
/// late, and until then the embedder would hand it out as if it were alive.
#[derive(Clone, Debug, Default)]
pub(crate) struct Watched {
    ids: Vec<ObjectId>,
    /// How many of them the last collection has kept.
    /// A young collection does not have to look at those.
    old: usize,
}

impl Heap {
    /// Has to follow everything that lets the embedder find `id`. More than once does no harm.
    pub(crate) fn watch(&mut self, id: ObjectId) {
        self.watched.ids.push(id);
    }

    /// Frees the dead ones as soon as marking has ended, and returns how many there were.
    /// `dispose` tells the embedder.
    pub(crate) fn release_watched(
        &mut self,
        full: bool,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) -> usize {
        let mut watched = core::mem::take(&mut self.watched);
        let first = if full { 0 } else { watched.old };
        let before = self.freed_count;
        let mut kept = first;
        for at in first..watched.ids.len() {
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
        self.watched = watched;
        (self.freed_count - before) as usize
    }
}
