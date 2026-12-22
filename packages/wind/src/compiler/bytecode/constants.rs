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

    /// Has to follow every change of the constants of a chunk that exists already, also when it is
    /// evicted or loaded. New chunks need no call, because they come after all marked ones.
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
    use core::cell::RefCell;
    use core::num::NonZeroU32;

    use super::*;
    use crate::compiler::bytecode::ChunkBody;
    use crate::compiler::{evict_chunk, restore_chunk};
    use crate::heap::SlabClass;
    use crate::host::CodeStore;
    use crate::value::ShapeId;
    use crate::vm::Vm;
    use crate::{DefaultHost, Engine};

    #[derive(Default)]
    struct Memory(RefCell<Vec<Vec<u8>>>);

    impl CodeStore for Memory {
        fn min_bytes(&self) -> usize {
            0
        }

        fn put(&self, bytes: &[u8]) -> Option<u32> {
            self.0.borrow_mut().push(bytes.to_vec());
            Some(self.0.borrow().len() as u32 - 1)
        }

        fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
            out.extend_from_slice(&self.0.borrow()[key as usize][offset..offset + len]);
            true
        }

        fn release(&self, _key: u32, _len: usize) {}
    }

    fn run(vm: &mut Vm, source: &str) -> String {
        let value = vm.eval_source(source, &mut DefaultHost).expect(source);
        let text = value.as_string();
        text.map_or_else(String::new, |id| vm.heap.strings.to_rust_string_lossy(id))
    }

    fn new_texts(vm: &Vm) -> usize {
        let mut count = 0;
        let visit = &mut |value: Value| count += usize::from(value.is_gc_managed());
        vm.chunks.visit_new_constants(visit);
        count
    }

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

    /// The store keeps the ids of the constants and not the texts. Whatever is loaded counts as
    /// new, although the collector has kept all of it alive in the meantime.
    #[test]
    fn constants_outlive_the_eviction_of_their_chunk() {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let first = vm.chunks.len() as u32 + 1;
        let expected = "some text and more of it 1";
        let source = "const tag = (parts) => parts;
            const words = () => ['some text', 'more of it'].join(' and ') + ' ' + tag`raw`.length;
            words()";
        assert_eq!(run(vm, source), expected);
        let ids = (first..=vm.chunks.len() as u32).filter_map(NonZeroU32::new);
        let ids: Vec<ChunkId> = ids.map(ChunkId::new).collect();
        let store = Memory::default();
        let filler = "for (let i = 0; i < 200; i++) 'filler number ' + i";
        for _ in 0..2 {
            vm.collect_young(&mut DefaultHost);
            assert_eq!(new_texts(vm), 0);
            for &id in &ids {
                assert!(evict_chunk(&mut vm.chunks, id, &store).expect("evict"));
            }
            assert!(new_texts(vm) > 0);
            vm.collect_young(&mut DefaultHost);
            assert_eq!(new_texts(vm), 0);
            run(vm, filler);
            vm.collect_garbage(&mut DefaultHost);
            run(vm, filler);
            for &id in &ids {
                restore_chunk(&mut vm.chunks, id, &store).expect("restore");
            }
            assert!(new_texts(vm) > 0);
            vm.collect_young(&mut DefaultHost);
            run(vm, filler);
            assert_eq!(run(vm, "words()"), expected);
        }
    }

    /// Without this the checks of the test builds could be blind. The first of them runs before
    /// every allocation in the gc_zeal build, and the other one before a young collection.
    #[test]
    #[should_panic(expected = "the collector was not told of the constant")]
    fn a_constant_that_nobody_reported_is_noticed() {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        run(vm, "'a text of its own'");
        let last = NonZeroU32::new(vm.chunks.len() as u32).expect("chunk");
        vm.collect_young(&mut DefaultHost);
        let text = Value::from_string(vm.heap.alloc_latin1(b"a young text"));
        let chunk = vm.chunks.get_mut(ChunkId::new(last)).expect("chunk");
        chunk.as_resident_mut().expect("body").consts.push(text);
        vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
        vm.collect_young(&mut DefaultHost);
    }
}
