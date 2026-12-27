// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The lists that grow most while a function is compiled. One function after the other fills the
//! same ones, and keeps a copy without the room that was left for more.

use core::mem::size_of;

use crate::atom::Atom;
use crate::compiler::bytecode::{
    Checkpoint, ChunkArena, ChunkBody, ChunkFlags, ExceptionHandler, SpanTable, SpanWriter, entry,
};
use crate::compiler::bytecode::fuse::fuse_superinstructions;
use crate::compiler::emit::FuncCtx;
#[cfg(any(debug_assertions, test, feature = "verify-bytecode"))]
use crate::compiler::verify::verify_chunk_inner;
use crate::heap::Heap;
use crate::parser::PError;
use crate::value::{ChunkId, Value};

const CODE_HINT: usize = 24;
const DETACHED_RELOCATE_BYTES: usize = 64 * 1024;

/// Threshold above which finished buffers are shrunk in place or dropped instead of pooled.
/// Keeps multi-megabyte function lists from crowding low memory and pinning the upper span.
const LARGE_BUF_BYTES: usize = 256 * 1024;

pub(crate) const PREALLOC_MIN_SOURCE: usize = 256 * 1024;
const PREALLOC_MAX_CODE_WORDS: usize = 1024 * 1024;
const PREALLOC_MAX_SPAN_BYTES: usize = 2 * 1024 * 1024;
const PREALLOC_MAX_CONSTS: usize = 64 * 1024;

fn take_in_place_with_hint<T>(list: &mut Vec<T>, hint: usize) -> Option<Box<[T]>> {
    let bytes = list.len().saturating_mul(size_of::<T>());
    if bytes < LARGE_BUF_BYTES || hint == 0 || (list.as_ptr() as usize) >= hint {
        return None;
    }
    Some(core::mem::take(list).into_boxed_slice())
}

fn finish_boxed<T: Clone>(list: &mut Vec<T>) -> Box<[T]> {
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
    spans: SpanWriter,
    ic_atoms: Vec<Atom>,
}

// Pre-allocates output buffers before parsing a large function so the finished chunk
// stays below the temporary AST and shrinks in place without pinning mid-heap holes.
pub(crate) struct PreallocBuffers {
    pub(crate) code: Vec<u32>,
    pub(crate) spans: SpanWriter,
    pub(crate) consts: Vec<Value>,
    pub(crate) ptrs: (usize, usize, usize),
}

impl PreallocBuffers {
    pub(crate) fn for_source(source_len: usize) -> Option<Self> {
        if source_len < PREALLOC_MIN_SOURCE {
            return None;
        }
        let mut code = Vec::new();
        code.try_reserve_exact((source_len / 5).min(PREALLOC_MAX_CODE_WORDS))
            .ok()?;
        let spans = SpanWriter::try_with_capacity((source_len / 2).min(PREALLOC_MAX_SPAN_BYTES))?;
        let mut consts = Vec::new();
        consts
            .try_reserve_exact((source_len / 128).min(PREALLOC_MAX_CONSTS))
            .ok()?;
        let ptrs = (
            code.as_ptr() as usize,
            spans.runs_ptr(),
            consts.as_ptr() as usize,
        );
        Some(Self {
            code,
            spans,
            consts,
            ptrs,
        })
    }
}

/// Has a set of lists for every level that functions are nested in, less those in use. Most
/// scripts need no more than two.
#[derive(Default)]
pub(crate) struct BufferPool {
    pool: Vec<Buffers>,
    prealloc_consts: Vec<Value>,
}

/// What a finished function keeps of its lists.
/// It never adds anything to them.
pub(crate) struct Finished {
    pub(crate) code: Box<[u32]>,
    pub(crate) spans: SpanTable,
    pub(crate) span_index: Box<[Checkpoint]>,
    pub(crate) ic_atoms: Box<[Atom]>,
}

impl BufferPool {
    pub(crate) fn preload_next(&mut self, pre: PreallocBuffers) {
        self.pool.push(Buffers {
            code: pre.code,
            spans: pre.spans,
            ic_atoms: Vec::new(),
        });
        self.prealloc_consts = pre.consts;
    }

    pub(crate) fn lend(&mut self, f: &mut FuncCtx) {
        let buffers = self.pool.pop().unwrap_or_else(|| Buffers {
            code: Vec::with_capacity(CODE_HINT),
            spans: SpanWriter::new(),
            ic_atoms: Vec::new(),
        });
        (f.code, f.spans, f.ic_atoms) = (buffers.code, buffers.spans, buffers.ic_atoms);
        if self.prealloc_consts.capacity() > 0 {
            f.consts = core::mem::take(&mut self.prealloc_consts);
        }
    }

    pub(crate) fn finish(&mut self, f: &mut FuncCtx) -> Finished {
        let hint = crate::heap::cell_table_hint();
        let code_bytes = f.code.capacity().saturating_mul(size_of::<u32>());
        let span_bytes = f.spans.runs_capacity();
        let ic_bytes = f.ic_atoms.capacity().saturating_mul(size_of::<Atom>());
        if hint == 0
            || (code_bytes < LARGE_BUF_BYTES
                && span_bytes < LARGE_BUF_BYTES
                && ic_bytes < LARGE_BUF_BYTES)
        {
            let (spans, span_index) = f.spans.finish(false);
            let finished = Finished {
                code: f.code.as_slice().into(),
                spans,
                span_index,
                ic_atoms: f.ic_atoms.as_slice().into(),
            };
            self.take_back(f);
            return finished;
        }
        // Shrink a large low-heap code buffer in place first; if it sits above the cell table,
        // drop large spans first so its copy lands in the low-heap hole instead of pinning top.
        let code_in_place = take_in_place_with_hint(&mut f.code, hint);
        let spans_in_place = span_bytes >= LARGE_BUF_BYTES && f.spans.runs_ptr() < hint;
        let (spans, span_index) = f.spans.finish(spans_in_place);
        let code = code_in_place.unwrap_or_else(|| finish_boxed(&mut f.code));
        let ic_atoms = take_in_place_with_hint(&mut f.ic_atoms, hint)
            .unwrap_or_else(|| finish_boxed(&mut f.ic_atoms));
        self.take_back(f);
        Finished {
            code,
            spans,
            span_index,
            ic_atoms,
        }
    }

    pub(crate) fn trim_for_reuse(&mut self) {
        self.pool.retain(|b| {
            b.code.capacity() <= 1024
                && b.spans.runs_capacity() <= 4096
                && b.ic_atoms.capacity() <= 256
        });
        self.pool.truncate(3);
        self.prealloc_consts = Vec::new();
    }

    pub(crate) fn take_back(&mut self, f: &mut FuncCtx) {
        let mut buffers = Buffers {
            code: core::mem::take(&mut f.code),
            spans: core::mem::take(&mut f.spans),
            ic_atoms: core::mem::take(&mut f.ic_atoms),
        };
        release_or_clear(&mut buffers.code);
        buffers.spans.release_large(LARGE_BUF_BYTES);
        release_or_clear(&mut buffers.ic_atoms);
        if buffers.code.capacity() > 0
            || buffers.spans.runs_capacity() > 0
            || buffers.ic_atoms.capacity() > 0
        {
            self.pool.push(buffers);
        }
    }
}

pub(crate) struct PendingChunk {
    pub(crate) func: Box<FuncCtx>,
    pub(crate) length: Option<u16>,
    pub(crate) pre_ptrs: (usize, usize, usize),
}

fn relocate_copy_vec<T: Copy>(src: &mut Vec<T>) -> Vec<T> {
    let old = core::mem::take(src);
    if old.is_empty() {
        return Vec::new();
    }
    old.as_slice().to_vec()
}

fn resolve_handlers(func: &FuncCtx) -> Result<(Vec<ExceptionHandler>, u32), PError> {
    let mut handlers = Vec::with_capacity(func.handlers_pending.len());
    for pending_h in &func.handlers_pending {
        let try_start = crate::compiler::label_pos(func, pending_h.try_start)? as u32;
        let try_end = crate::compiler::label_pos(func, pending_h.try_end)? as u32;
        let handler_pc = crate::compiler::label_pos(func, pending_h.handler)? as u32;
        handlers.push(ExceptionHandler {
            try_start,
            try_end,
            handler_pc,
            catch_reg: pending_h.catch_reg,
            is_finally: pending_h.is_finally,
        });
    }
    let body_start = match func.body_label {
        Some(label) => crate::compiler::label_pos(func, label)? as u32,
        None => 0,
    };
    Ok((handlers, body_start))
}

// Finalizes a root or lazy chunk after its AST has been dropped so large buffers
// relocate into the freed AST hole instead of pinning the upper heap span.
#[allow(clippy::boxed_local)]
#[optimize(size)]
pub(crate) fn finalize_detached(
    pending: Box<PendingChunk>,
    heap: &mut Heap,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, PError> {
    let PendingChunk {
        mut func,
        length,
        pre_ptrs,
    } = *pending;
    let (pre_code_ptr, pre_spans_ptr, pre_consts_ptr) = pre_ptrs;
    func.const_map = Default::default();
    func.atom_map = Default::default();
    func.name_consts = Default::default();
    func.upvalue_cache = Default::default();
    func.scopes.clear();
    func.scopes.shrink_to_fit();
    func.const_regs = Default::default();
    func.ic_shared_map = Default::default();
    func.dynamic_scopes.clear();
    func.dynamic_scopes.shrink_to_fit();
    func.yield_cleanups = Vec::new();
    func.break_stack.clear();
    func.break_depths.clear();
    crate::compiler::resolve_jumps(&mut func)?;
    let max_regs = func.max_regs.max(1);
    let (handlers, body_start) = resolve_handlers(&func)?;
    func.labels.clear();
    func.labels.shrink_to_fit();
    func.fixups.clear();
    func.fixups.shrink_to_fit();
    func.handlers_pending = Vec::new();
    let code_in_place = pre_code_ptr != 0 && func.code.as_ptr() as usize == pre_code_ptr;
    let spans_in_place = pre_spans_ptr != 0 && func.spans.runs_ptr() == pre_spans_ptr;
    let consts_in_place = pre_consts_ptr != 0 && func.consts.as_ptr() as usize == pre_consts_ptr;
    let large = func
        .code
        .capacity()
        .saturating_mul(size_of::<u32>())
        .saturating_add(func.spans.runs_capacity())
        >= DETACHED_RELOCATE_BYTES;
    let (spans, span_index) = func.spans.finish(spans_in_place);
    func.spans = SpanWriter::new();
    let code: Box<[u32]> = if code_in_place {
        core::mem::take(&mut func.code).into_boxed_slice()
    } else {
        let boxed: Box<[u32]> = func.code.as_slice().into();
        func.code = Vec::new();
        boxed
    };
    let ic_atoms: Box<[Atom]> = func.ic_atoms.as_slice().into();
    func.ic_atoms = Vec::new();
    let consts = if consts_in_place {
        func.consts.shrink_to_fit();
        core::mem::take(&mut func.consts)
    } else if large {
        relocate_copy_vec(&mut func.consts)
    } else {
        core::mem::take(&mut func.consts)
    };
    let (chunk_atoms, child_chunks, upvalues, const_arrays, class_defs) = if large {
        let const_arrays = if func.const_arrays.is_empty() {
            Box::default()
        } else {
            let mut moved = Vec::with_capacity(func.const_arrays.len());
            moved.append(&mut func.const_arrays);
            func.const_arrays = Vec::new();
            moved.into_boxed_slice()
        };
        let class_defs = if func.class_defs.is_empty() {
            Box::default()
        } else {
            let mut moved = Vec::with_capacity(func.class_defs.len());
            moved.append(&mut func.class_defs);
            func.class_defs = Vec::new();
            moved.into_boxed_slice()
        };
        (
            relocate_copy_vec(&mut func.chunk_atoms),
            relocate_copy_vec(&mut func.child_chunks),
            relocate_copy_vec(&mut func.upvalues),
            const_arrays,
            class_defs,
        )
    } else {
        (
            core::mem::take(&mut func.chunk_atoms),
            core::mem::take(&mut func.child_chunks),
            core::mem::take(&mut func.upvalues),
            core::mem::take(&mut func.const_arrays).into_boxed_slice(),
            core::mem::take(&mut func.class_defs).into_boxed_slice(),
        )
    };
    let cold = ChunkBody::pack_cold(
        chunk_atoms,
        handlers.into_boxed_slice(),
        child_chunks,
        const_arrays,
        span_index,
        body_start,
    );
    let mut body = ChunkBody {
        name: func.name,
        inferred_name: Atom::INVALID,
        flags: ChunkFlags(func.flags),
        param_count: func.param_count,
        length: length.unwrap_or(func.param_count),
        max_regs,
        code,
        consts,
        ics: Box::default(),
        ic_atoms,
        pics: Box::default(),
        upvalues,
        spans,
        source_span: func.source_span,
        cold,
        expected_slots: func.expected_slots,
        ctor_samples: func.ctor_samples,
        source_id: 0,
    };
    body.set_class_defs(class_defs);
    if func.steps_before_jump {
        let mut targets = Vec::new();
        fuse_superinstructions(&mut body, &mut targets);
    }
    #[cfg(any(debug_assertions, test, feature = "verify-bytecode"))]
    verify_chunk_inner(&body)?;
    debug_assert_eq!(entry::scan_code(&body.code), Some(func.scan_bits));
    body.flags.0 |= entry::flags_from_scan(func.scan_bits);
    let id = chunks.push(body);
    heap.external.set_code_bytes(chunks.page_bytes());
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::{
        LARGE_BUF_BYTES, PREALLOC_MIN_SOURCE, PendingChunk, PreallocBuffers, finalize_detached,
        finish_boxed, release_or_clear, take_in_place_with_hint,
    };
    use crate::Engine;
    use crate::atom::Atom;
    use crate::compiler::bytecode::SpanWriter;
    use crate::compiler::emit::{Fixup, FixupKind, FuncCtx};
    use crate::error::Span;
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

    #[test]
    fn prealloc_buffers_threshold_and_detached_large_lazy_function() {
        assert!(PreallocBuffers::for_source(PREALLOC_MIN_SOURCE - 1).is_none());
        let pre = PreallocBuffers::for_source(PREALLOC_MIN_SOURCE).expect("prealloc");
        assert!(pre.code.capacity() >= PREALLOC_MIN_SOURCE / 5);
        assert!(pre.spans.runs_capacity() >= PREALLOC_MIN_SOURCE / 2);
        assert!(pre.consts.capacity() >= PREALLOC_MIN_SOURCE / 128);
        assert!(pre.ptrs.0 != 0 && pre.ptrs.1 != 0 && pre.ptrs.2 != 0);

        let body = "s += 1; s += 2; s += 3; /* 0123456789abcdef */\n".repeat(6000);
        let source = format!(
            "function big(a, b = 1) {{ let s = 0; {body} \
             return s + a + b; }} [big.length, big(10)].join(',')"
        );
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation(256);
        assert_eq!(engine.eval_script(&source).expect("big"), "1,36011");

        let source = format!(
            "var missing; function bad() {{ let s = 0; {body} \
             return missing.prop; }} bad()"
        );
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation(256);
        let error = engine
            .realm_mut()
            .vm
            .eval_source(&source, &mut crate::DefaultHost)
            .expect_err("missing prop");
        let span = error.span.expect("span");
        assert!(source[span.start as usize..span.end as usize].contains("prop"));
    }

    #[test]
    fn detached_finalization_handles_large_jump_expansion_and_try_catch() {
        let body = "s += 1; s += 2; s += 3;\n".repeat(12000);
        let source = format!(
            "function big(flag) {{ let s = 0; try {{ if (flag) {{ {body} }} \
             throw new Error(s + ':boom'); }} catch (e) {{ return e.message; }} }} \
             [big(false), big(true)].join('|')"
        );
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation(256);
        assert_eq!(
            engine.eval_script(&source).expect("big"),
            "0:boom|72000:boom"
        );
    }

    #[test]
    fn detached_finalization_reports_late_compile_error_and_rolls_back() {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation(256);
        let pad = "/* 0123456789abcdef0123456789abcdef */\n".repeat(7000);
        let source = format!(
            "var fns = (function outer() {{ \
             let x = 1; \
             function broken() {{ {pad} return x; }} \
             function ok() {{ return 42; }} \
             return [broken, ok]; \
             }})();"
        );
        engine.eval_script(&source).expect("setup");
        let vm = &mut engine.realm_mut().vm;
        let broken_id = vm
            .lazy_store
            .entries
            .iter()
            .enumerate()
            .find_map(|(index, entry)| {
                (entry.is_live()
                    && (entry.source_end - entry.source_start) as usize >= PREALLOC_MIN_SOURCE
                    && vm.lazy_store.plan_len_of(index as u32, entry) > 0)
                    .then_some(index as u32)
            })
            .expect("deferred large closure");
        vm.lazy_store.set_plan_len(broken_id, 0);
        for _ in 0..2 {
            let err = engine.eval_script("fns[0]()").expect_err("plan miss");
            assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
            assert_eq!(err.message, "lazy upvalue plan missed capture");
        }
        assert_eq!(engine.eval_script("fns[1]()").expect("ok"), "42");

        let mut func = FuncCtx::new(None, false, false, Atom::INVALID);
        func.code = vec![0];
        func.spans = SpanWriter::from_slice(&[Span::default()]);
        func.labels.push(Some((1usize << 23) + 1));
        func.fixups.push(Fixup {
            pc: 0,
            label: 0,
            kind: FixupKind::Rel24,
        });
        let pending = PendingChunk {
            func: Box::new(func),
            length: None,
            pre_ptrs: (0, 0, 0),
        };
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let chunks_before = vm.chunks.len();
        let error = finalize_detached(Box::new(pending), &mut vm.heap, &mut vm.chunks)
            .expect_err("jump range")
            .into_inner();
        assert_eq!(error.message, "jump delta out of 24-bit range");
        assert_eq!(vm.chunks.len(), chunks_before);
    }
}
