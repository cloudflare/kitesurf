// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constants stay the same for as long as their chunk does. Those that one collection has marked
//! are of no interest to the young ones after it, and a large script has very many of them.

use super::ChunkArena;
use crate::value::{ChunkId, Value};

impl ChunkArena {
    /// Leaves out what the last collection has marked. New chunks are in a list, because the
    /// number of one that was freed long ago says nothing about the age of what has it now.
    pub(crate) fn visit_new_constants(&self, visit: &mut impl FnMut(Value)) {
        for &id in self.recent.iter().chain(&self.renewed) {
            let constants = self.get(id).map_or(&[][..], |chunk| chunk.constants());
            constants.iter().for_each(|&value| visit(value));
        }
    }

    /// The other half of `visit_new_constants`, for the check that nothing in it is young.
    /// Only a chunk that changed without a call of `renew_constants` can fail it.
    #[cfg(test)]
    pub(crate) fn visit_marked_constants(&self, visit: &mut impl FnMut(Value)) {
        let new = self.recent.iter().chain(&self.renewed).copied();
        let mut new: Vec<u32> = new.map(|id| id.0.get()).collect();
        crate::cold_sort::cold_sort_u32(&mut new, &mut |left, right| left.cmp(&right));
        new.dedup();
        for id in (0..self.len()).map(ChunkId::from_index) {
            let chunk = self
                .get(id)
                .filter(|_| new.binary_search(&id.0.get()).is_err());
            let constants = chunk.map_or(&[][..], |chunk| chunk.constants());
            constants.iter().for_each(|&value| visit(value));
        }
    }

    /// Has to follow every collection that marked the constants, and no other one.
    /// The next young collection relies on it.
    pub(crate) fn constants_are_marked(&mut self) {
        self.recent = Vec::new();
        self.renewed = Vec::new();
    }

    /// Has to follow every change of the constants of a chunk that exists already.
    /// New chunks need no call.
    pub(crate) fn renew_constants(&mut self, id: ChunkId) {
        self.renewed.push(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::ChunkBody;
    use crate::vm::Vm;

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

    fn count_marked(chunks: &ChunkArena) -> usize {
        let mut count = 0;
        chunks.visit_marked_constants(&mut |_| count += 1);
        count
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
        assert_eq!(new_constants(&chunks), [3, 4]);
        chunks.renew_constants(template);
        assert_eq!(new_constants(&chunks), [3, 4, 2]);
        assert_eq!(count_marked(&chunks), 0);
        chunks.constants_are_marked();
        assert!(new_constants(&chunks).is_empty());
        assert_eq!(count_marked(&chunks), 3);
    }

    #[test]
    fn a_chunk_in_the_place_of_a_removed_one_is_new() {
        let mut chunks = ChunkArena::new();
        chunks.push(body(1));
        chunks.constants_are_marked();
        let mark = chunks.mark();
        chunks.push(body(2));
        chunks.truncate(mark);
        chunks.push(body(3));
        assert_eq!(new_constants(&chunks), [3]);
    }

    #[test]
    fn a_chunk_with_the_number_of_a_freed_one_is_new() {
        let mut vm = Vm::new();
        let dead = vm.chunks.push(body(1));
        let kept = vm.chunks.push(body(2));
        vm.chunks.hold(kept);
        vm.collect_garbage(&mut crate::DefaultHost);
        assert!(new_constants(&vm.chunks).is_empty());
        assert_eq!(vm.chunks.push(body(3)), dead);
        assert_eq!(new_constants(&vm.chunks), [3]);
        assert_eq!(count_marked(&vm.chunks), 1);
    }

    /// The realm of a page is a copy of one that no collection has seen since its builtins were
    /// installed. The first one of the page may be a young one.
    #[test]
    fn the_constants_of_the_builtins_are_new_at_first() {
        let mut chunks = ChunkArena::new();
        chunks.push(body(1));
        chunks.mark_builtins();
        assert_eq!(new_constants(&chunks.clone()), [1]);
    }
}
