// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The lists that grow most while a function is compiled. One function after the other fills the
//! same ones, and keeps a copy without the room that was left for more.

use core::mem::size_of;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::{Checkpoint, SpanTable, UpvalueDesc};
use crate::compiler::emit::FuncCtx;
use crate::error::Span;
use crate::value::{ChunkId, Value};

const CODE_HINT: usize = 24;

/// Threshold above which finished buffers are shrunk in place or dropped instead of pooled.
/// Keeps multi-megabyte function lists from crowding low memory and pinning the upper span.
const LARGE_BUF_BYTES: usize = 256 * 1024;

fn take_in_place_with_hint<T>(list: &mut Vec<T>, hint: usize) -> Option<Box<[T]>> {
    let bytes = list.len().saturating_mul(size_of::<T>());
    if bytes < LARGE_BUF_BYTES || hint == 0 || (list.as_ptr() as usize) >= hint {
        return None;
    }
    Some(core::mem::take(list).into_boxed_slice())
}

fn large<T>(list: &Vec<T>) -> bool {
    list.capacity().saturating_mul(size_of::<T>()) >= LARGE_BUF_BYTES
}

fn finish_boxed<T: Clone>(list: &mut Vec<T>) -> Box<[T]> {
    let owned = list.as_slice().into();
    if large(list) {
        *list = Vec::new();
    }
    owned
}

fn finish_list<T: Clone>(list: &mut Vec<T>, hint: usize) -> Vec<T> {
    if list.is_empty() {
        return Vec::new();
    }
    if let Some(owned) = take_in_place_with_hint(list, hint) {
        return owned.into_vec();
    }
    list.as_slice().to_vec()
}

fn release_or_clear<T>(list: &mut Vec<T>) {
    if large(list) {
        *list = Vec::new();
    } else {
        list.clear();
    }
}

struct Buffers {
    code: Vec<u32>,
    spans: Vec<Span>,
    ic_atoms: Vec<Atom>,
    consts: Vec<Value>,
    upvalues: Vec<UpvalueDesc>,
    chunk_atoms: Vec<Atom>,
    child_chunks: Vec<ChunkId>,
}

/// Has a set of lists for every level that functions are nested in, less those in use. Most
/// scripts need no more than two.
#[derive(Default)]
pub(crate) struct BufferPool {
    levels: SmallVec<[Buffers; 2]>,
    span_runs: Vec<u8>,
    span_index: Vec<Checkpoint>,
}

/// What a finished function keeps of its lists.
/// It never adds anything to them.
pub(crate) struct Finished {
    pub(crate) code: Box<[u32]>,
    pub(crate) spans: SpanTable,
    pub(crate) span_index: Box<[Checkpoint]>,
    pub(crate) ic_atoms: Box<[Atom]>,
    pub(crate) consts: Vec<Value>,
    pub(crate) upvalues: Vec<UpvalueDesc>,
    pub(crate) chunk_atoms: Vec<Atom>,
    pub(crate) child_chunks: Vec<ChunkId>,
}

impl BufferPool {
    pub(crate) fn lend(&mut self, f: &mut FuncCtx) {
        let buffers = self.levels.pop().unwrap_or_else(|| Buffers {
            code: Vec::with_capacity(CODE_HINT),
            spans: Vec::with_capacity(CODE_HINT),
            ic_atoms: Vec::new(),
            consts: Vec::new(),
            upvalues: Vec::new(),
            chunk_atoms: Vec::new(),
            child_chunks: Vec::new(),
        });
        (f.code, f.spans, f.ic_atoms) = (buffers.code, buffers.spans, buffers.ic_atoms);
        (f.consts, f.upvalues) = (buffers.consts, buffers.upvalues);
        (f.chunk_atoms, f.child_chunks) = (buffers.chunk_atoms, buffers.child_chunks);
    }

    pub(crate) fn finish(&mut self, f: &mut FuncCtx) -> Finished {
        let hint = crate::heap::cell_table_hint();
        let span_bytes = f.spans.capacity().saturating_mul(size_of::<Span>());
        let any_large = large(&f.code)
            || large(&f.spans)
            || large(&f.ic_atoms)
            || large(&f.consts)
            || large(&f.upvalues)
            || large(&f.chunk_atoms)
            || large(&f.child_chunks);
        if hint == 0 || !any_large {
            let (spans, span_index) =
                SpanTable::pack_indexed_into(&f.spans, &mut self.span_runs, &mut self.span_index);
            release_or_clear(&mut self.span_runs);
            release_or_clear(&mut self.span_index);
            let finished = Finished {
                code: f.code.as_slice().into(),
                spans,
                span_index,
                ic_atoms: f.ic_atoms.as_slice().into(),
                consts: finish_list(&mut f.consts, hint),
                upvalues: finish_list(&mut f.upvalues, hint),
                chunk_atoms: finish_list(&mut f.chunk_atoms, hint),
                child_chunks: finish_list(&mut f.child_chunks, hint),
            };
            self.take_back(f);
            return finished;
        }
        // Shrink a large low-heap code buffer in place first; if it sits above the cell table,
        // drop large spans first so its copy lands in the low-heap hole instead of pinning top.
        let code_in_place = take_in_place_with_hint(&mut f.code, hint);
        let (spans, span_index) = SpanTable::pack_indexed(&f.spans);
        if span_bytes >= LARGE_BUF_BYTES {
            f.spans = Vec::new();
        }
        let code = code_in_place.unwrap_or_else(|| finish_boxed(&mut f.code));
        let ic_atoms = take_in_place_with_hint(&mut f.ic_atoms, hint)
            .unwrap_or_else(|| finish_boxed(&mut f.ic_atoms));
        let consts = finish_list(&mut f.consts, hint);
        let upvalues = finish_list(&mut f.upvalues, hint);
        let chunk_atoms = finish_list(&mut f.chunk_atoms, hint);
        let child_chunks = finish_list(&mut f.child_chunks, hint);
        self.take_back(f);
        Finished {
            code,
            spans,
            span_index,
            ic_atoms,
            consts,
            upvalues,
            chunk_atoms,
            child_chunks,
        }
    }

    pub(crate) fn take_back(&mut self, f: &mut FuncCtx) {
        let mut buffers = Buffers {
            code: core::mem::take(&mut f.code),
            spans: core::mem::take(&mut f.spans),
            ic_atoms: core::mem::take(&mut f.ic_atoms),
            consts: core::mem::take(&mut f.consts),
            upvalues: core::mem::take(&mut f.upvalues),
            chunk_atoms: core::mem::take(&mut f.chunk_atoms),
            child_chunks: core::mem::take(&mut f.child_chunks),
        };
        release_or_clear(&mut buffers.code);
        release_or_clear(&mut buffers.spans);
        release_or_clear(&mut buffers.ic_atoms);
        release_or_clear(&mut buffers.consts);
        release_or_clear(&mut buffers.upvalues);
        release_or_clear(&mut buffers.chunk_atoms);
        release_or_clear(&mut buffers.child_chunks);
        if buffers.code.capacity() > 0
            || buffers.spans.capacity() > 0
            || buffers.ic_atoms.capacity() > 0
            || buffers.consts.capacity() > 0
            || buffers.upvalues.capacity() > 0
            || buffers.chunk_atoms.capacity() > 0
            || buffers.child_chunks.capacity() > 0
        {
            self.levels.push(buffers);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LARGE_BUF_BYTES, finish_boxed, release_or_clear, take_in_place_with_hint};
    use crate::Engine;
    use crate::value::ChunkId;

    /// Functions of very different size, one in the other and one after the other. Each has to get
    /// its own code, and none may keep the room that a longer one has needed.
    #[test]
    fn functions_keep_their_own_code_without_spare_room() {
        let long = "t = t * 2 + o.a; o.b = t; ".repeat(60);
        let source = format!(
            "var o = {{ a: 1, b: 0 }};
             function big(t) {{ {long} return t }}
             function outer(n) {{ {long_n} const inner = (t) => {{ {long} return () => t % 1000 }}; return inner(n)() }}
             var small = (x) => x + o.a; class K {{ v = o.a; m() {{ return this.v + small(1) }} }}
             [big(0) % 1000 === outer(0), small(4), new K().m(), ((a) => (b) => a + b)(1)(2)].join()",
            long_n = "o.b = n; ".repeat(40),
        );
        for lazy in [false, true] {
            let mut engine = Engine::new().expect("engine");
            engine.realm_mut().vm.lazy_enabled = false;
            if lazy {
                engine.realm_mut().vm.enable_lazy_compilation_forced();
            }
            let first = engine.realm().vm.chunks.len();
            let result = engine.eval_script(&source).expect("functions");
            assert_eq!(result, "true,5,3,3", "lazy: {lazy}");
            let chunks = &engine.realm().vm.chunks;
            let mut count = 0;
            for id in (first..chunks.len()).map(ChunkId::from_index) {
                let body = chunks.get(id).and_then(|chunk| chunk.as_resident());
                let Some(body) = body else { continue };
                // The code that runs the field initializers is added to a constructor later.
                // Only its list may have room for more.
                assert!(body.ics.is_empty() || body.ic_atoms.is_empty());
                count += 1;
            }
            assert!(count >= 9, "{count}");
        }
    }

    #[test]
    fn large_buffer_helpers_shrink_below_hint_and_drop_from_pool() {
        let count = LARGE_BUF_BYTES / size_of::<u32>();
        let mut big = Vec::with_capacity(count + 64);
        big.extend(0..count as u32);
        let ptr = big.as_ptr() as usize;
        assert!(take_in_place_with_hint(&mut big, 0).is_none());
        assert!(take_in_place_with_hint(&mut big, ptr).is_none());
        let owned = take_in_place_with_hint(&mut big, ptr.saturating_add(1)).expect("taken");
        assert_eq!(owned.len(), count);
        assert_eq!(owned[0], 0);
        assert_eq!(owned[count - 1], (count - 1) as u32);
        assert_eq!(big.capacity(), 0);

        let mut pinned = Vec::with_capacity(count + 32);
        pinned.extend(1..=count as u32);
        let copied = finish_boxed(&mut pinned);
        assert_eq!(copied.len(), count);
        assert_eq!(pinned.capacity(), 0);

        let mut small = Vec::with_capacity(32);
        small.extend([7u32, 8, 9]);
        let small_copy = finish_boxed(&mut small);
        assert_eq!(&*small_copy, [7, 8, 9]);
        assert!(small.capacity() >= 32);
        release_or_clear(&mut small);
        assert!(small.is_empty() && small.capacity() >= 32);

        let mut drop_me = Vec::<u32>::with_capacity(count);
        drop_me.push(1);
        release_or_clear(&mut drop_me);
        assert_eq!(drop_me.capacity(), 0);
    }
}
