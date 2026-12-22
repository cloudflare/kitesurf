// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constants stay the same for as long as their chunk does. Those that one collection has marked
//! are of no interest to the young ones after it, and a large script has very many of them.

use super::{Chunk, ChunkArena, ChunkStorage};
use crate::value::{ChunkId, Value};

/// The chunks whose constants the last collection has marked are the first `len` ones, except
/// for those in `renewed`, which were given other constants since then.
#[derive(Clone, Debug, Default)]
pub(super) struct Marked {
    len: usize,
    renewed: Vec<ChunkId>,
}

impl Chunk {
    /// An evicted chunk still refers to its constants, because the store only keeps their ids.
    /// They have to be there when it is loaded again.
    fn constants(&self) -> &[Value] {
        match &self.storage {
            ChunkStorage::Resident(body) => &body.consts,
            ChunkStorage::Swapped(meta) => &meta.roots,
        }
    }
}

impl ChunkArena {
    pub(crate) fn visit_constants(&self, visit: &mut impl FnMut(Value)) {
        for chunk in &self.chunks {
            chunk.constants().iter().for_each(|&value| visit(value));
        }
    }

    /// Leaves out what the last collection has marked. That stays alive until a full collection,
    /// which has to visit everything.
    pub(crate) fn visit_new_constants(&self, visit: &mut impl FnMut(Value)) {
        let renewed = self.marked.renewed.iter();
        let renewed = renewed.filter_map(|&id| self.get(id));
        for chunk in renewed.chain(self.chunks.iter().skip(self.marked.len)) {
            chunk.constants().iter().for_each(|&value| visit(value));
        }
    }

    /// The other half of `visit_new_constants`, for the check that nothing in it is young.
    /// Only a chunk that changed without a call of `renew_constants` can fail it.
    #[cfg(test)]
    pub(crate) fn visit_marked_constants(&self, visit: &mut impl FnMut(Value)) {
        let renewed = |index: usize| {
            let mut ids = self.marked.renewed.iter();
            ids.any(|id| id.0.get() as usize == index + 1)
        };
        for (index, chunk) in self.chunks.iter().take(self.marked.len).enumerate() {
            if !renewed(index) {
                chunk.constants().iter().for_each(|&value| visit(value));
            }
        }
    }

    /// Has to follow every collection that marked the constants, and no other one.
    /// The next young collection relies on it.
    pub(crate) fn constants_are_marked(&mut self) {
        self.marked.len = self.chunks.len();
        self.marked.renewed.clear();
    }

    /// Has to follow every change of the constants of a chunk that exists already.
    /// New chunks need no call, because they come after all marked ones.
    pub(crate) fn renew_constants(&mut self, id: ChunkId) {
        self.limit_marked();
        if id.0.get() as usize <= self.marked.len {
            self.marked.renewed.push(id);
        }
    }

    /// Another chunk can take the place of one that was removed.
    /// It must not count as marked.
    pub(super) fn limit_marked(&mut self) {
        self.marked.len = self.marked.len.min(self.chunks.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::ChunkBody;

    fn body(constant: i32) -> ChunkBody {
        ChunkBody {
            consts: vec![Value::from_i32(constant)],
            ..ChunkBody::default()
        }
    }

    fn new_constants(chunks: &ChunkArena) -> Vec<i32> {
        let mut found = Vec::new();
        chunks.visit_new_constants(&mut |value| found.push(value.as_i32().expect("number")));
        found
    }

    #[test]
    fn only_what_was_added_or_replaced_since_the_last_collection_is_new() {
        let mut chunks = ChunkArena::new();
        let stub = chunks.push(body(1));
        let template = chunks.push(body(2));
        assert_eq!(new_constants(&chunks), [1, 2]);
        chunks.constants_are_marked();
        assert!(new_constants(&chunks).is_empty());
        chunks.push(body(3));
        let root = chunks.push(body(4));
        assert_eq!(new_constants(&chunks), [3, 4]);
        assert!(chunks.replace_lazy_chunk(stub, root));
        assert_eq!(new_constants(&chunks), [4, 3]);
        chunks.renew_constants(template);
        assert_eq!(new_constants(&chunks), [4, 2, 3]);
        let mut marked = 0;
        chunks.visit_marked_constants(&mut |_| marked += 1);
        assert_eq!(marked, 0);
        chunks.constants_are_marked();
        assert!(new_constants(&chunks).is_empty());
        chunks.visit_marked_constants(&mut |_| marked += 1);
        assert_eq!(marked, 3);
    }

    #[test]
    fn a_chunk_in_the_place_of_a_removed_one_is_new() {
        let mut chunks = ChunkArena::new();
        let first = chunks.push(body(1));
        let second = chunks.push(body(2));
        chunks.constants_are_marked();
        chunks.truncate(1);
        chunks.push(body(3));
        assert_eq!(new_constants(&chunks), [3]);
        chunks.constants_are_marked();
        assert!(chunks.replace_lazy_chunk(first, second));
        chunks.push(body(4));
        assert_eq!(new_constants(&chunks), [3, 4]);
    }
}
