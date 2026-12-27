// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which code a full collection reaches. What only dead code refers to is dead as well, and a
//! script that ran once often leaves large strings behind.

use super::mark::Work;
use super::weak;
use crate::builtins::error::stack::source_offset_at;
use crate::compiler::bytecode::ChunkArena;
use crate::compiler::lazy_store::LazyStore;
use crate::heap::bits::BitSet;
use crate::heap::{Edges, Heap, StackTraceData};
use crate::value::ChunkId;
use crate::vm::CallFrame;

/// The tables of the VM that a collection needs to free code. A stub of a function that was
/// never called has an entry in the second one.
pub(crate) struct Code<'a> {
    pub(crate) chunks: &'a mut ChunkArena,
    pub(crate) lazy: &'a mut LazyStore,
    pub(crate) frames: &'a [CallFrame],
}

impl Code<'_> {
    /// Marks objects and code in turns, because each of them can be the only one to refer to the
    /// other. The code is freed first, so that the heap counts only what is really left.
    #[optimize(size)]
    pub(super) fn mark_and_sweep(self, heap: &mut Heap, work: &mut Work) -> usize {
        let Self {
            chunks,
            lazy,
            frames,
        } = self;
        let mut reached = ReachedCode::new(chunks);
        // Their closures keep the code as well, but a frame has its address. The part of a
        // generator for its parameters is not the code of any closure.
        frames.iter().for_each(|frame| reached.reach(frame.chunk()));
        loop {
            reached.read(chunks, work);
            work.code = Some(reached);
            weak::mark_all(heap, work);
            let Some(marks) = work.code.take() else {
                return 0;
            };
            reached = marks;
            if reached.queue.is_empty() {
                break;
            }
        }
        // Unreached named chunks lose their span tables during sweep, so resolve any live stack
        // frames pointing into them before their bodies are stripped.
        let is_live = |chunk: ChunkId| reached.is_live(chunk);
        heap.stack_traces.for_each_marked_mut(|trace| {
            let StackTraceData::Frames(frames, _) = trace else {
                return;
            };
            for frame in frames.iter_mut() {
                if !frame.resolved && !is_live(frame.chunk) {
                    frame.offset = source_offset_at(chunks, frame.chunk, frame.offset);
                    frame.resolved = true;
                }
            }
        });
        let freed = chunks.sweep(&reached, lazy);
        if freed > 0 {
            crate::heap::literal_sites::drop_dead_literal_chunks(heap, is_live);
        }
        heap.external.set_code_bytes(chunks.page_bytes());
        freed
    }
}

/// Tells the table of chunks what it may free. Everything that remembers the number of a chunk
/// has to be found while marking, because the table uses the numbers again.
#[derive(Default)]
pub(crate) struct ReachedCode {
    live: BitSet,
    named: BitSet,
    queue: Vec<ChunkId>,
    bytes: usize,
}

impl ReachedCode {
    fn new(chunks: &ChunkArena) -> Self {
        let len = chunks.len();
        let mut reached = Self {
            live: BitSet::with_len(len),
            named: BitSet::with_len(len),
            ..Self::default()
        };
        let stays = chunks.builtins().chain(chunks.held().iter().copied());
        stays.for_each(|id| reached.reach(id));
        reached
    }

    /// Memory of the code that the page can still run.
    /// The builtins are left out.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether a stack trace mentions the chunk. It shows the name and the URL of the function,
    /// which can be long gone by the time something reads the trace.
    pub(crate) fn is_named(&self, id: ChunkId) -> bool {
        self.named.contains(id.index() as u32)
    }

    pub(crate) fn is_live(&self, id: ChunkId) -> bool {
        self.live.contains(id.index() as u32)
    }

    /// Visits what was not reached, from the last chunk to the first. Most code of a page stays,
    /// and 64 chunks that all do cost one comparison.
    pub(crate) fn each_unreached(&self, len: usize, mut visit: impl FnMut(ChunkId)) {
        let visit = |index: u32| visit(ChunkId::from_index(index as usize));
        self.live.each_absent(len, visit);
    }

    /// The mark comes first, so that a function with many closures is in the queue only once.
    /// Whatever is in the queue gets read.
    #[inline]
    pub(super) fn reach(&mut self, id: ChunkId) {
        if self.live.insert(id.index() as u32) {
            self.queue.push(id);
        }
    }

    pub(super) fn keep_name(&mut self, id: ChunkId) {
        self.named.insert(id.index() as u32);
    }

    /// Reads the chunks in the queue and all that they can start, and queues their constants. It
    /// does not mark the script around a function, which nobody can run again.
    #[optimize(size)]
    fn read(&mut self, chunks: &ChunkArena, work: &mut Work) {
        while let Some(id) = self.queue.pop() {
            let Some(chunk) = chunks.get(id) else {
                continue;
            };
            #[cfg(test)]
            crate::counters::count(crate::counters::Event::CodeVisit);
            if !chunks.is_builtin(id) {
                self.bytes += chunk.bytes();
            }
            for &value in chunk.constants() {
                work.value(value);
            }
            chunks.parts(id).for_each(|part| self.reach(part));
        }
    }
}
