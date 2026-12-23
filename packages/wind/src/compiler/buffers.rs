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
        let finished = Finished {
            code: f.code.as_slice().into(),
            spans: SpanTable::pack(&f.spans),
            ics: f.ics.as_slice().into(),
        };
        self.take_back(f);
        finished
    }

    pub(crate) fn take_back(&mut self, f: &mut FuncCtx) {
        let mut buffers = Buffers {
            code: core::mem::take(&mut f.code),
            spans: core::mem::take(&mut f.spans),
            ics: core::mem::take(&mut f.ics),
        };
        buffers.code.clear();
        buffers.spans.clear();
        buffers.ics.clear();
        self.0.push(buffers);
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::compiler::bytecode::ChunkFlags;
    use crate::error::ErrorKind;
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
             function pure(a, b) {{ return a + b }}
             [big(0) % 1000 === outer(0), small(4), new K().m(), ((a) => (b) => a + b)(1)(2), pure(2, 3)].join()",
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
            assert_eq!(result, "true,5,3,3,5", "lazy: {lazy}");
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
                assert_eq!(body.consts.capacity(), body.consts.len());
                assert_eq!(body.atoms.capacity(), body.atoms.len());
                assert_eq!(body.upvalues.capacity(), body.upvalues.len());
                assert_eq!(body.handlers.capacity(), body.handlers.len());
                assert_eq!(body.child_chunks.capacity(), body.child_chunks.len());
                count += 1;
            }
            assert!(count >= 10, "{count}");
            let vm = &engine.realm().vm;
            let pure = (first..vm.chunks.len())
                .map(ChunkId::from_index)
                .filter_map(|id| vm.chunks.get(id)?.as_resident())
                .find(|body| vm.atoms.resolve(body.name) == Some("pure"))
                .expect("pure chunk");
            assert!(pure.ics.is_empty());
            assert_eq!(pure.ics.capacity(), 0);
        }
    }

    fn heavy_source() -> String {
        let mut source = String::from(
            "var setterHits = 0, trace = [];
             function log(x) { trace.push(x); return x; }
             Object.defineProperty(Object.prototype, 'p205', {
               set() { setterHits++; },
               configurable: true,
             });
             function heavy(log) {
               const t = {",
        );
        for i in 0..210 {
            if i > 0 {
                source.push_str(", ");
            }
            source.push_str(&format!("p{i}: {i}"));
        }
        source.push_str(" };\n");
        for i in 0..80 {
            source.push_str(&format!("  t.w{i} = {i};\n"));
        }
        source.push_str(
            "  let sum = 0;
               for (const v of [1, 2, 3]) sum += v;
               class C { m() { return 7 } }
               const xs = [4, 5];
               const rest = [...xs];
               const [head, ...tail] = [6, 7, 8];
               const obj = { tail: 9 };
               const box = { get run() { trace.push('get'); return (arg) => 11; } };
               const order = box.run(log('arg'));
               let stack = '';
               try {
                 let bad = null;
                 try { bad.overflowProp; } catch (e) { throw new Error('boom'); }
               } catch (e) {
                 stack = e.message + ':' + (e.stack.indexOf('heavy') >= 0);
               }
               return [t.p205 === 205, t.w0 === 0, t.w79 === 79, sum === 6,
                 new C().m() === 7, rest.join('') === '45', head === 6,
                 tail.join('') === '78', obj?.tail === 9, order === 11,
                 stack === 'boom:true', setterHits === 0,
                 heavy.toString().startsWith('function heavy')].join(',');
             }
             var out = heavy(log);
             [out, trace.join('|'), setterHits].join(';');",
        );
        source
    }

    #[test]
    fn ic_slot_exhaustion_preserves_semantics_order_to_string_and_stacks() {
        let source = heavy_source();
        let checks = vec!["true"; 13].join(",");
        let expected = format!("{checks};get|arg;0");
        for lazy in [false, true] {
            let mut engine = Engine::new().expect("engine");
            engine.realm_mut().vm.lazy_enabled = false;
            if lazy {
                engine.realm_mut().vm.enable_lazy_compilation_forced();
            }
            let first = engine.realm().vm.chunks.len();
            let result = engine.eval_script(&source).expect("heavy");
            assert_eq!(result, expected, "lazy: {lazy}");
            let vm = &engine.realm().vm;
            let heavy = (first..vm.chunks.len())
                .map(ChunkId::from_index)
                .filter_map(|id| vm.chunks.get(id)?.as_resident())
                .find(|body| vm.atoms.resolve(body.name) == Some("heavy"))
                .expect("heavy chunk");
            assert_eq!(heavy.ics.len(), 256, "lazy: {lazy}");
            assert_eq!(heavy.ics.capacity(), 256, "lazy: {lazy}");
            let error = engine
                .eval_script("let a; let a;")
                .expect_err("duplicate lexical");
            assert_eq!(error.kind, ErrorKind::SyntaxError);
            assert_eq!(error.message, "Identifier 'a' has already been declared");
        }
    }

    #[test]
    fn explicit_derived_constructor_without_ics_still_checks_super() {
        let return_null = "class A {}
             class B extends A { constructor() { return null; } }
             try { new B(); 'ok' } catch (e) { e.name }";
        let no_super = "class A {}
             class C extends A { constructor() { 1 + 2; } }
             try { new C(); 'ok' } catch (e) { e.name }";
        for lazy in [false, true] {
            let mut engine = Engine::new().expect("engine");
            engine.realm_mut().vm.lazy_enabled = false;
            if lazy {
                engine.realm_mut().vm.enable_lazy_compilation_forced();
            }
            let first = engine.realm().vm.chunks.len();
            let result = engine.eval_script(return_null).expect("return null");
            assert_eq!(result, "TypeError", "lazy: {lazy}");
            let result = engine.eval_script(no_super).expect("no super");
            assert_eq!(result, "ReferenceError", "lazy: {lazy}");
            let vm = &engine.realm().vm;
            let mut derived = 0;
            for id in (first..vm.chunks.len()).map(ChunkId::from_index) {
                let Some(body) = vm.chunks.get(id).and_then(|chunk| chunk.as_resident()) else {
                    continue;
                };
                if body.flags.has(ChunkFlags::DERIVED_CTOR) {
                    assert!(body.ics.is_empty());
                    assert_eq!(body.ics.capacity(), 0);
                    derived += 1;
                }
            }
            assert!(derived >= 2, "lazy: {lazy}, derived: {derived}");
        }
    }
}
