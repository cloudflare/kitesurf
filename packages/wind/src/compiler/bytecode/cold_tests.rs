// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;

use super::*;
use crate::Engine;
use crate::atom::Atom;
use crate::compiler::bytecode::{Opcode, encode_abx};
use crate::error::Span;
use crate::value::ChunkId;
use crate::compiler::{deserialize_chunk, evict_chunk, restore_chunk, serialize_chunk, verify_chunk};
use crate::host::CodeStore;

#[derive(Default)]
struct MemStore {
    entries: RefCell<Vec<Vec<u8>>>,
    released: RefCell<Vec<u32>>,
}

impl CodeStore for MemStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.borrow_mut();
        entries.push(bytes.to_vec());
        Some(entries.len() as u32)
    }

    fn read(&self, key: u32, _offset: usize, _len: usize, out: &mut Vec<u8>) -> bool {
        out.extend_from_slice(&self.entries.borrow()[key as usize - 1]);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        self.released.borrow_mut().push(key);
    }
}

fn chunk_named(engine: &Engine, first: usize, name: &str) -> ChunkId {
    let vm = &engine.realm().vm;
    let atom = vm
        .atoms
        .find(name)
        .unwrap_or_else(|| panic!("missing atom {name}"));
    (first..vm.chunks.len())
        .map(ChunkId::from_index)
        .find(|&id| vm.chunks.get(id).is_some_and(|chunk| chunk.name() == atom))
        .unwrap_or_else(|| panic!("missing chunk {name}"))
}

#[test]
fn unrun_functions_stay_cold_and_all_entry_paths_warm_ics() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.lazy_enabled = false;
    let first = engine.realm().vm.chunks.len();
    let result = engine
        .eval_script(
            "function cold_never_run(o) { return o.x + o.y; }
             function cold_plain_fn(o) { return o.a + o.m(2); }
             function cold_ctor_fn(v) { this.v = v; }
             class ColdBase { constructor(v) { this.b = v; } }
             class ColdSub extends ColdBase { constructor(v) { super(v + 1); this.s = v * 2; } }
             function* cold_gen_fn(o) { yield o.g; yield o.h; }
             async function cold_async_sync(o) { return o.p; }
             async function cold_async_await(o) { const x = await o.p; return x + o.q; }
             const cold_box = { _v: 10, get val() { return this._v; }, set val(x) { this._v = x + 1; } };
             function cold_bound_fn(o) { return o.k; }
             const cold_bf = cold_bound_fn.bind(null, { k: 7 });
             class ColdPriv { #x = 4; cold_priv_read() { return this.#x; } }
             var cold_a1 = 0, cold_a2 = 0;
             cold_async_sync({ p: 9 }).then(v => { cold_a1 = v; });
             cold_async_await({ p: 10, q: 3 }).then(v => { cold_a2 = v; });
             cold_box.val = 20;
             const cold_sub = new ColdSub(3);
             const cold_g = cold_gen_fn({ g: 8, h: 9 });
             [
               cold_plain_fn({ a: 1, m(n) { return n * 3; } }),
               new cold_ctor_fn(5).v,
               cold_sub.b,
               cold_sub.s,
               cold_g.next().value,
               cold_g.next().value,
               cold_box.val,
               cold_bf(),
               new ColdPriv().cold_priv_read(),
             ].join(\",\")",
        )
        .expect("script");
    assert_eq!(result, "7,5,4,6,8,9,21,7,4");
    assert_eq!(
        engine
            .eval_script("cold_a1 + ',' + cold_a2")
            .expect("async"),
        "9,13"
    );
    let never = chunk_named(&engine, first, "cold_never_run");
    let body = engine
        .realm()
        .vm
        .chunks
        .get(never)
        .and_then(|chunk| chunk.as_resident())
        .expect("cold_never_run");
    assert!(body.ics.is_empty());
    assert_eq!(body.ic_atoms.len(), 2);
    assert!(body.cold.is_none());
    for name in [
        "cold_plain_fn",
        "cold_ctor_fn",
        "cold_gen_fn",
        "cold_async_sync",
        "cold_async_await",
        "cold_bound_fn",
    ] {
        let id = chunk_named(&engine, first, name);
        let body = engine
            .realm()
            .vm
            .chunks
            .get(id)
            .and_then(|chunk| chunk.as_resident())
            .unwrap_or_else(|| panic!("{name} not resident"));
        assert!(!body.ics.is_empty(), "{name} not warm");
        assert!(body.ic_atoms.is_empty(), "{name} kept cold atoms");
    }
    let chunks = &engine.realm().vm.chunks;
    let private_warm = (first..chunks.len())
        .map(ChunkId::from_index)
        .filter_map(|id| chunks.get(id).and_then(|chunk| chunk.as_resident()))
        .any(|body| body.ics.iter().any(|ic| ic.private_place().is_some()));
    assert!(private_warm, "private member access not warm");
}

#[test]
fn lazy_compiled_and_swapped_chunks_warm_ics_on_entry() {
    let mut lazy = Engine::new().expect("engine");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    let first = lazy.realm().vm.chunks.len();
    let result = lazy
        .eval_script(
            "function cold_deferred_fn(o) { o.b = o.a + 1; return o.m(o.b); } \
             cold_deferred_fn({ a: 4, b: 0, m(v) { return v * 10; } })",
        )
        .expect("lazy");
    assert_eq!(result, "50");
    let id = chunk_named(&lazy, first, "cold_deferred_fn");
    let body = lazy
        .realm()
        .vm
        .chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("cold_deferred_fn");
    assert!(!body.ics.is_empty() && body.ic_atoms.is_empty());

    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.lazy_enabled = false;
    let first = engine.realm().vm.chunks.len();
    engine
        .eval_script("function cold_swap_target(o) { return o.x + o.y; }")
        .expect("define");
    let id = chunk_named(&engine, first, "cold_swap_target");
    {
        let vm = &mut engine.realm_mut().vm;
        let body = vm
            .chunks
            .get(id)
            .and_then(|chunk| chunk.as_resident())
            .expect("cold target");
        assert!(body.ics.is_empty() && body.ic_atoms.len() == 2);
        let store = MemStore::default();
        assert!(evict_chunk(&mut vm.chunks, &[], id, &store).expect("evict"));
        restore_chunk(&mut vm.chunks, id, &store).expect("restore");
        let body = vm
            .chunks
            .get(id)
            .and_then(|chunk| chunk.as_resident())
            .expect("restored target");
        assert!(body.ics.is_empty() && body.ic_atoms.len() == 2);
    }
    assert_eq!(
        engine
            .eval_script("cold_swap_target({ x: 11, y: 31 })")
            .expect("first run"),
        "42"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let body = vm
            .chunks
            .get(id)
            .and_then(|chunk| chunk.as_resident())
            .expect("warm target");
        assert!(!body.ics.is_empty() && body.ic_atoms.is_empty());
        let store = MemStore::default();
        assert!(evict_chunk(&mut vm.chunks, &[], id, &store).expect("evict warm"));
        restore_chunk(&mut vm.chunks, id, &store).expect("restore warm");
    }
    assert_eq!(
        engine
            .eval_script("cold_swap_target({ x: 20, y: 22 })")
            .expect("second run"),
        "42"
    );
}

#[test]
fn no_props_function_allocates_zero_ic_atoms_and_for_of_survives_many_props() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.lazy_enabled = false;
    let first = engine.realm().vm.chunks.len();
    engine
        .eval_script("function cold_no_props(a, b) { return a + b; }")
        .expect("define");
    let id = chunk_named(&engine, first, "cold_no_props");
    let body = engine
        .realm()
        .vm
        .chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("cold_no_props");
    assert!(body.ics.is_empty() && body.ic_atoms.is_empty());

    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.lazy_enabled = false;
    let props: String = (0..200).map(|index| format!("s += o.p{index};")).collect();
    let object: String = (0..200)
        .map(|index| format!("p{index}: 1"))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        "function cold_many_props(o) {{ let s = 0; {props} \
         for (const v of [1, 2, 3]) s += v; return s; }} \
         cold_many_props({{{object}}})"
    );
    assert_eq!(engine.eval_script(&source).expect("many props"), "206");
}

#[test]
fn cold_tables_swap_roundtrip_and_verifier_rejections() {
    let spans: Vec<Span> = (0..300u32)
        .map(|at| Span::new(10 + at * 2, 11 + at * 2))
        .collect();
    let child = ChunkId::from_index(0);
    let atom = Atom(7);
    let code: Vec<u32> = (0..300).map(|_| encode_abx(Opcode::Return, 0, 0)).collect();
    let mut body = ChunkBody {
        max_regs: 1,
        code: code.into_boxed_slice(),
        ic_atoms: Box::from([atom]),
        cold: ChunkBody::pack_cold(
            vec![Atom(8)],
            Box::from([ExceptionHandler {
                try_start: 0,
                try_end: 300,
                handler_pc: 1,
                catch_reg: 0,
                is_finally: false,
            }]),
            vec![child],
            Box::from([ConstArray::I32(vec![1i32; 16].into_boxed_slice())]),
            Box::default(),
            1,
        ),
        ..ChunkBody::default()
    };
    body.set_spans(&spans);
    verify_chunk(&body).expect("cold body verifies");
    let bytes = serialize_chunk(&body);
    assert_eq!(
        u16::from_le_bytes([bytes[4], bytes[5]]),
        crate::compiler::swap::SWAP_VERSION
    );
    let decoded = deserialize_chunk(&bytes).expect("decode");
    assert_eq!(decoded.ic_count(), body.ic_count());
    assert_eq!(decoded.ic_atom(0), body.ic_atom(0));
    assert_eq!(decoded.atoms(), body.atoms());
    assert_eq!(decoded.handlers(), body.handlers());
    assert_eq!(decoded.child_chunks(), body.child_chunks());
    assert_eq!(decoded.const_arrays().len(), 1);
    assert!(decoded.const_arrays()[0].same(&body.const_arrays()[0]));
    assert_eq!(decoded.span_index(), body.span_index());
    assert_eq!(decoded.body_start(), body.body_start());
    assert_eq!(decoded.span_at(257), body.span_at(257));
    verify_chunk(&decoded).expect("decoded cold body verifies");

    let mut both = body.clone();
    both.ics = Box::from([InlineCache::new(atom)]);
    assert!(verify_chunk(&both).is_err());

    let mut many = body.clone();
    many.ic_atoms = vec![atom; 257].into_boxed_slice();
    assert!(verify_chunk(&many).is_err());

    let mut private = body.clone();
    private.ic_atoms = Box::from([InlineCache::private(5).atom]);
    assert!(verify_chunk(&private).is_err());

    let mut bad_span = body.clone();
    let byte = bad_span.spans.runs.len() as u32 + 1;
    let cold = bad_span.cold.as_deref_mut().expect("cold");
    cold.span_index = Box::from([Checkpoint {
        word: 0,
        byte,
        start: 0,
    }]);
    assert!(verify_chunk(&bad_span).is_err());

    let mut only_spans = ChunkBody::default();
    only_spans.set_spans(&spans);
    assert!(only_spans.cold.is_some());
    only_spans.set_spans(&[]);
    assert!(only_spans.cold.is_none());
}

#[test]
fn pending_text_preserves_function_and_class_to_string_and_drains() {
    let source = "function alpha(x) { return x + 1; }\n\
                  class Explicit { constructor(x) { this.x = x; } }\n\
                  class Synth { m() { return 1; } }\n\
                  function outer() { function inner() { return 2; } return inner.toString(); }\n\
                  [alpha.toString(), Explicit.toString(), Synth.toString(), outer()].join(\"|\")";
    let expected = "function alpha(x) { return x + 1; }|\
                    class Explicit { constructor(x) { this.x = x; } }|\
                    class Synth { m() { return 1; } }|\
                    function inner() { return 2; }";
    for lazy in [false, true] {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.lazy_enabled = false;
        if lazy {
            engine.realm_mut().vm.enable_lazy_compilation_forced();
        }
        let result = engine.eval_script(source).expect("toString");
        assert_eq!(result, expected, "lazy: {lazy}");
        let chunks = &engine.realm().vm.chunks;
        assert!(chunks.pending_text.is_empty(), "lazy: {lazy}");
        assert_eq!(chunks.pending_text.capacity(), 0, "lazy: {lazy}");
    }
}

#[test]
fn set_text_span_past_tail_window_preserves_class_to_string() {
    let source = r#"class Many {
  constructor(x) { this.x = x; }
  m1() { return 1; }
  m2() { return 2; }
  m3() { return 3; }
  m4() { return 4; }
  m5() { return 5; }
  m6() { return 6; }
}
[Many.toString().startsWith("class Many"), new Many(7).x].join("|")"#;
    for lazy in [false, true] {
        let mut engine = Engine::new().expect("engine");
        if lazy {
            engine.realm_mut().vm.enable_lazy_compilation_forced();
        }
        let result = engine.eval_script(source).expect("class");
        assert_eq!(result, "true|7", "lazy: {lazy}");
        let chunks = &engine.realm().vm.chunks;
        assert!(chunks.pending_text.is_empty());
        assert_eq!(chunks.pending_text.capacity(), 0);
    }
}
