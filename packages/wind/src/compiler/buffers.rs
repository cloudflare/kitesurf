// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The lists that grow most while a function is compiled. One function after the other fills the
//! same ones, and keeps a copy without the room that was left for more.

use smallvec::SmallVec;

use crate::compiler::bytecode::{InlineCache, SpanTable};
use crate::compiler::emit::FuncCtx;
use crate::error::Span;

const CODE_HINT: usize = 24;

/// Threshold above which finished buffers are shrunk in place or dropped instead of pooled.
/// Keeps multi-megabyte function lists from crowding low memory and pinning the upper span.
const LARGE_BUF_BYTES: usize = 256 * 1024;

fn take_in_place_with_hint<T>(list: &mut Vec<T>, hint: usize) -> Option<Vec<T>> {
    let bytes = list.len().saturating_mul(size_of::<T>());
    if bytes < LARGE_BUF_BYTES || hint == 0 || (list.as_ptr() as usize) >= hint {
        return None;
    }
    let mut owned = core::mem::take(list);
    owned.shrink_to_fit();
    Some(owned)
}

fn finish_vec<T: Clone>(list: &mut Vec<T>) -> Vec<T> {
    let owned = list.as_slice().into();
    if list.capacity().saturating_mul(size_of::<T>()) >= LARGE_BUF_BYTES {
        *list = Vec::new();
    }
    owned
}

fn release_or_clear<T>(list: &mut Vec<T>) {
    if list.capacity().saturating_mul(size_of::<T>()) >= LARGE_BUF_BYTES {
        *list = Vec::new();
    } else {
        list.clear();
    }
}

struct Buffers {
    code: Vec<u32>,
    spans: Vec<Span>,
    ics: Vec<InlineCache>,
}

/// Has a set of lists for every level that functions are nested in, less those in use. Most
/// scripts need no more than two.
#[derive(Default)]
pub(crate) struct BufferPool(SmallVec<[Buffers; 2]>);

/// What a finished function keeps of its lists.
/// It never adds anything to them.
pub(crate) struct Finished {
    pub(crate) code: Vec<u32>,
    pub(crate) spans: SpanTable,
    pub(crate) ics: Vec<InlineCache>,
}

impl BufferPool {
    pub(crate) fn lend(&mut self, f: &mut FuncCtx) {
        let buffers = self.0.pop().unwrap_or_else(|| Buffers {
            code: Vec::with_capacity(CODE_HINT),
            spans: Vec::with_capacity(CODE_HINT),
            ics: Vec::new(),
        });
        (f.code, f.spans, f.ics) = (buffers.code, buffers.spans, buffers.ics);
    }

    pub(crate) fn finish(&mut self, f: &mut FuncCtx) -> Finished {
        let hint = crate::heap::cell_table_hint();
        let code_bytes = f.code.capacity().saturating_mul(size_of::<u32>());
        let span_bytes = f.spans.capacity().saturating_mul(size_of::<Span>());
        let ic_bytes = f.ics.capacity().saturating_mul(size_of::<InlineCache>());
        if hint == 0
            || (code_bytes < LARGE_BUF_BYTES
                && span_bytes < LARGE_BUF_BYTES
                && ic_bytes < LARGE_BUF_BYTES)
        {
            let finished = Finished {
                code: f.code.as_slice().into(),
                spans: SpanTable::pack(&f.spans),
                ics: f.ics.as_slice().into(),
            };
            self.take_back(f);
            return finished;
        }
        // Shrink a large low-heap code buffer in place first; if it sits above the cell table,
        // drop large spans first so its copy lands in the low-heap hole instead of pinning top.
        let code_in_place = take_in_place_with_hint(&mut f.code, hint);
        let spans = SpanTable::pack(&f.spans);
        if span_bytes >= LARGE_BUF_BYTES {
            f.spans = Vec::new();
        }
        let code = code_in_place.unwrap_or_else(|| finish_vec(&mut f.code));
        let ics =
            take_in_place_with_hint(&mut f.ics, hint).unwrap_or_else(|| finish_vec(&mut f.ics));
        self.take_back(f);
        Finished { code, spans, ics }
    }

    pub(crate) fn take_back(&mut self, f: &mut FuncCtx) {
        let mut buffers = Buffers {
            code: core::mem::take(&mut f.code),
            spans: core::mem::take(&mut f.spans),
            ics: core::mem::take(&mut f.ics),
        };
        release_or_clear(&mut buffers.code);
        release_or_clear(&mut buffers.spans);
        release_or_clear(&mut buffers.ics);
        if buffers.code.capacity() > 0 || buffers.spans.capacity() > 0 || buffers.ics.capacity() > 0
        {
            self.0.push(buffers);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LARGE_BUF_BYTES, finish_vec, release_or_clear, take_in_place_with_hint};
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
                let is_patched = body.name == crate::atom::Atom::INVALID;
                assert!(is_patched || body.code.capacity() == body.code.len());
                assert_eq!(body.ics.capacity(), body.ics.len());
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
        assert_eq!(owned.capacity(), count);
        assert_eq!(owned[0], 0);
        assert_eq!(owned[count - 1], (count - 1) as u32);
        assert_eq!(big.capacity(), 0);

        let mut pinned = Vec::with_capacity(count + 32);
        pinned.extend(1..=count as u32);
        let copied = finish_vec(&mut pinned);
        assert_eq!(copied.len(), count);
        assert_eq!(copied.capacity(), count);
        assert_eq!(pinned.capacity(), 0);

        let mut small = Vec::with_capacity(32);
        small.extend([7u32, 8, 9]);
        let small_copy = finish_vec(&mut small);
        assert_eq!(small_copy, [7, 8, 9]);
        assert!(small.capacity() >= 32);
        release_or_clear(&mut small);
        assert!(small.is_empty() && small.capacity() >= 32);

        let mut drop_me = Vec::<u32>::with_capacity(count);
        drop_me.push(1);
        release_or_clear(&mut drop_me);
        assert_eq!(drop_me.capacity(), 0);
    }
}
