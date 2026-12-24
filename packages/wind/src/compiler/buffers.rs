// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The lists that grow most while a function is compiled. One function after the other fills the
//! same ones, and keeps a copy without the room that was left for more.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::{Checkpoint, SpanTable};
use crate::compiler::emit::FuncCtx;
use crate::error::Span;

const CODE_HINT: usize = 24;

struct Buffers {
    code: Vec<u32>,
    spans: Vec<Span>,
    ic_atoms: Vec<Atom>,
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
    pub(crate) span_index: Box<[Checkpoint]>,
    pub(crate) ic_atoms: Box<[Atom]>,
}

impl BufferPool {
    pub(crate) fn lend(&mut self, f: &mut FuncCtx) {
        let buffers = self.0.pop().unwrap_or_else(|| Buffers {
            code: Vec::with_capacity(CODE_HINT),
            spans: Vec::with_capacity(CODE_HINT),
            ic_atoms: Vec::new(),
        });
        (f.code, f.spans, f.ic_atoms) = (buffers.code, buffers.spans, buffers.ic_atoms);
    }

    pub(crate) fn finish(&mut self, f: &mut FuncCtx) -> Finished {
        let (spans, span_index) = SpanTable::pack_indexed(&f.spans);
        let finished = Finished {
            code: f.code.as_slice().into(),
            spans,
            span_index,
            ic_atoms: f.ic_atoms.as_slice().into(),
        };
        self.take_back(f);
        finished
    }

    pub(crate) fn take_back(&mut self, f: &mut FuncCtx) {
        let mut buffers = Buffers {
            code: core::mem::take(&mut f.code),
            spans: core::mem::take(&mut f.spans),
            ic_atoms: core::mem::take(&mut f.ic_atoms),
        };
        buffers.code.clear();
        buffers.spans.clear();
        buffers.ic_atoms.clear();
        self.0.push(buffers);
    }
}

#[cfg(test)]
mod tests {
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
                assert!(body.ics.is_empty() || body.ic_atoms.is_empty());
                count += 1;
            }
            assert!(count >= 9, "{count}");
        }
    }
}
