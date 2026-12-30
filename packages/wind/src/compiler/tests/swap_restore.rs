// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Swapped code comes back transparently when a store is installed, and never with a bad body.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use alloc::vec;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkBody, ChunkStorage, ExtOp, Opcode, SpanTable, SwappedChunk, VerifiedChunkBody, decode_op,
    encode_abx, encode_sjx,
};
use crate::compiler::{deserialize_chunk, restore_chunk, serialize_chunk, verify_chunk};
use crate::error::{ErrorKind, JsError};
use crate::host::CodeStore;
use crate::value::{ChunkId, Value};
use crate::vm::Vm;
use crate::Engine;

#[derive(Default)]
struct MemStore {
    entries: Mutex<HashMap<u32, Vec<u8>>>,
    next: AtomicU32,
    fail_read: AtomicBool,
}

impl MemStore {
    fn put_bytes(&self, bytes: Vec<u8>) -> u32 {
        let key = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.entries.lock().expect("entries").insert(key, bytes);
        key
    }
}

impl CodeStore for MemStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        Some(self.put_bytes(bytes.to_vec()))
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        if self.fail_read.load(Ordering::Relaxed) {
            return false;
        }
        let entries = self.entries.lock().expect("entries");
        let Some(bytes) = entries.get(&key) else {
            return false;
        };
        let Some(slice) = bytes.get(offset..offset.saturating_add(len)) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(slice);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        self.entries.lock().expect("entries").remove(&key);
    }
}

struct StaticStore(Vec<u8>);

impl CodeStore for StaticStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, _bytes: &[u8]) -> Option<u32> {
        None
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        if key != 1 || offset != 0 || len != self.0.len() {
            return false;
        }
        out.clear();
        out.extend_from_slice(&self.0);
        true
    }

    fn release(&self, _key: u32, _len: usize) {}
}

fn engine_with_store() -> (Engine, Arc<MemStore>) {
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemStore::default());
    engine.realm_mut().vm.set_code_store(store.clone());
    (engine, store)
}

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn global_chunk(vm: &Vm, name: &str) -> ChunkId {
    let atom = vm
        .atoms
        .find(name)
        .unwrap_or_else(|| panic!("no atom {name}"));
    let value = vm
        .global_binding(atom)
        .unwrap_or_else(|| panic!("no global {name}"))
        .value;
    let id = value.as_object().expect("global is not an object");
    crate::vm::upvalue::closure_chunk(vm.heap.header(id))
        .unwrap_or_else(|| panic!("{name} has no chunk"))
}

fn evict(vm: &mut Vm, chunk: ChunkId, store: &dyn CodeStore) {
    assert!(
        vm.evict_chunk(chunk, store).expect("evict"),
        "chunk was not evicted"
    );
    assert!(vm.chunks.get(chunk).expect("chunk").as_resident().is_none());
}

#[test]
fn an_evicted_function_restores_on_call() {
    let (mut engine, store) = engine_with_store();
    run(&mut engine, "function add(a, b) { return a + b } add(1, 2)");
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "add");
    evict(vm, chunk, store.as_ref());
    assert_eq!(run(&mut engine, "add(3, 4)"), "7");
    assert!(
        engine
            .realm()
            .vm
            .chunks
            .get(chunk)
            .expect("chunk")
            .as_resident()
            .is_some()
    );
}

#[test]
fn an_evicted_string_const_array_restores_with_its_strings() {
    let (mut engine, store) = engine_with_store();
    let expected = "Sun|Mon|Tue|Wed|日本語|a string longer than the short-string form holds";
    run(
        &mut engine,
        "function days() { return [\"Sun\", \"Mon\", \"Tue\", \"Wed\", \"日本語\", \
         \"a string longer than the short-string form holds\"]; } days().join(\"|\")",
    );
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "days");
    evict(vm, chunk, store.as_ref());
    vm.collect_garbage(&mut crate::DefaultHost);
    assert_eq!(run(&mut engine, "days().join(\"|\")"), expected);
}

#[test]
fn an_evicted_async_function_resumes_after_await() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "var result = 0; async function af(x) { const y = await x; return y + 1 } 0",
    );
    engine.eval_value("var p = af(41); 0").expect("start");
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "af");
    evict(vm, chunk, store.as_ref());
    run(&mut engine, "0");
    run(&mut engine, "p.then((v) => { result = v }); 0");
    assert_eq!(run(&mut engine, "result"), "42");
}

#[test]
fn an_evicted_generator_resumes_on_next() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "function* gen() { const x = yield 1; return x + 1 } var g = gen(); var first = g.next().value; 0",
    );
    assert_eq!(run(&mut engine, "first"), "1");
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "gen");
    evict(vm, chunk, store.as_ref());
    assert_eq!(run(&mut engine, "g.next(41).value"), "42");
    assert_eq!(run(&mut engine, "g.next().done"), "true");
}

#[test]
fn an_evicted_async_generator_resumes_on_next() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "async function* ag() { const x = yield 1; return x + 1 } var it = ag(); var a = 0, b = ''; it.next().then((r) => { a = r.value }); 0",
    );
    assert_eq!(run(&mut engine, "a"), "1");
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "ag");
    evict(vm, chunk, store.as_ref());
    run(
        &mut engine,
        "it.next(41).then((r) => { b = r.value + ':' + r.done }); 0",
    );
    assert_eq!(run(&mut engine, "[a, b].join('|')"), "1|42:true");
}

#[test]
fn an_evicted_generator_prologue_with_body_try_restores() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "var closed = 0;
         function makeIter() {
           return {
             [Symbol.iterator]() {
               return {
                 next() { return { value: 1, done: false } },
                 return() { closed++; return { done: true } },
               };
             },
           };
         }
         function* gen([a] = makeIter(), b = (() => 2)()) {
           try { yield a + b; } catch (e) { return 'caught:' + e; }
         }
         function* genFail([a] = makeIter(), b = (() => { throw 'param'; })()) {
           try { yield a; } catch (e) { return 'caught:' + e; }
         }
         var g1 = gen();
         var closedAfterGen = closed;
         var err1 = '', err2 = '';
         var closedBeforeFail2 = 0;
         try { genFail(); } catch (e) { err1 = e; }
         var closedFirst = closed;
         0",
    );
    assert_eq!(run(&mut engine, "g1.next().value"), "3");
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "gen");
    let prologue_id = vm
        .chunks
        .prologue(chunk)
        .and_then(|p| p.chunk)
        .expect("prologue chunk");
    assert!(
        verify_chunk(
            vm.chunks
                .get(prologue_id)
                .and_then(|c| c.as_resident())
                .expect("resident")
        )
        .is_ok()
    );
    evict(vm, prologue_id, store.as_ref());
    assert_eq!(run(&mut engine, "gen().next().value"), "3");
    let vm = &mut engine.realm_mut().vm;
    let fail_chunk = global_chunk(vm, "genFail");
    let fail_prologue_id = vm
        .chunks
        .prologue(fail_chunk)
        .and_then(|p| p.chunk)
        .expect("genFail prologue chunk");
    evict(vm, fail_prologue_id, store.as_ref());
    assert_eq!(
        run(
            &mut engine,
            "closedBeforeFail2 = closed; try { genFail(); } catch (e) { err2 = e; } 0"
        ),
        "0"
    );
    assert_eq!(
        run(
            &mut engine,
            "[err1, err2, closedFirst - closedAfterGen, closed - closedBeforeFail2].join('|')"
        ),
        "param|param|1|1"
    );
}

#[test]
fn an_evicted_method_with_super_restores() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "class A { m() { return 10 } } class B extends A { m() { return super.m() + 1 } } \
         var b = new B(); var am = A.prototype.m; var bm = B.prototype.m; b.m()",
    );
    let vm = &mut engine.realm_mut().vm;
    let base = global_chunk(vm, "am");
    let sub = global_chunk(vm, "bm");
    evict(vm, base, store.as_ref());
    evict(vm, sub, store.as_ref());
    assert_eq!(run(&mut engine, "b.m()"), "11");
}

#[test]
fn metadata_and_stack_survive_eviction() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "function evictedFn(a, b) { return new Error('boom') } var saved = evictedFn(1, 2); 0",
    );
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "evictedFn");
    evict(vm, chunk, store.as_ref());
    let text = run(
        &mut engine,
        "[evictedFn.name, evictedFn.length, evictedFn.toString().includes('new Error'), \
          saved.stack.split('\\n').some((line) => line.includes('evictedFn'))].join('|')",
    );
    assert_eq!(text, "evictedFn|2|true|true");
}

#[test]
fn an_evicted_parent_with_a_lazy_inner_function_still_compiles() {
    let (mut engine, store) = engine_with_store();
    let vm = &mut engine.realm_mut().vm;
    vm.enable_lazy_compilation_forced();
    run(
        &mut engine,
        "function outer() { return function inner() { return 41 } } var inner = outer(); 0",
    );
    let vm = &mut engine.realm_mut().vm;
    let parent = global_chunk(vm, "outer");
    evict(vm, parent, store.as_ref());
    assert_eq!(run(&mut engine, "inner()"), "41");
    assert!(
        engine
            .realm()
            .vm
            .chunks
            .get(parent)
            .expect("chunk")
            .as_resident()
            .is_none()
    );
    assert_eq!(run(&mut engine, "outer()()"), "41");
    assert_eq!(run(&mut engine, "inner() + outer()()"), "82");
}

#[test]
fn a_failed_store_read_is_catchable_and_other_functions_work() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "function broken() { return 7 } function fine() { return 9 } broken(); fine(); 0",
    );
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "broken");
    evict(vm, chunk, store.as_ref());
    store.fail_read.store(true, Ordering::Relaxed);
    let caught = run(
        &mut engine,
        "try { broken() } catch (e) { e.name + ':' + e.message }",
    );
    assert!(caught.starts_with("InternalError:"), "{caught}");
    assert!(caught.contains("missing swapped chunk bytes"), "{caught}");
    assert_eq!(run(&mut engine, "fine()"), "9");
}

#[test]
fn restore_rejects_tampered_store_bytes() {
    let (mut engine, store) = engine_with_store();
    run(&mut engine, "function tampered() { return 7 } tampered()");
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "tampered");
    evict(vm, chunk, store.as_ref());
    let key = match &vm.chunks.get(chunk).expect("chunk").storage {
        ChunkStorage::Swapped(meta) => meta.key as u32,
        _ => panic!("chunk was not swapped"),
    };
    {
        let mut entries = store.entries.lock().expect("entries");
        let bytes = entries.get_mut(&key).expect("stored bytes");
        if let Some(last) = bytes.last_mut() {
            *last ^= 0xff;
        }
    }
    let error = restore_chunk(&mut vm.chunks, chunk, store.as_ref()).expect_err("tampered");
    assert_eq!(error.kind, ErrorKind::InternalError);
    assert!(
        error.message.contains("digest mismatch"),
        "{}",
        error.message
    );
}

#[test]
fn an_evicted_global_read_works_after_resolve_globals_by_name() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "var g = 5; function readG() { return g } readG(); readG(); 0",
    );
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "readG");
    let has_slot = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some_and(|body| {
            body.code
                .iter()
                .any(|word| decode_op(*word) == Opcode::GetGlobalSlot)
        });
    assert!(has_slot, "the global read was not resolved to a slot");
    assert!(
        crate::compiler::evict_chunk(&mut vm.chunks, &vm.frames, chunk, store.as_ref())
            .expect("evict")
    );
    vm.resolve_globals_by_name();
    assert_eq!(run(&mut engine, "readG()"), "5");
    assert_eq!(run(&mut engine, "readG()"), "5");
}

#[test]
fn vm_restore_chunk_names_globals_after_resolve_globals_by_name() {
    let (mut engine, store) = engine_with_store();
    run(
        &mut engine,
        "var g = 5; function readG() { return g } readG(); readG(); 0",
    );
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "readG");
    evict(vm, chunk, store.as_ref());
    vm.resolve_globals_by_name();
    vm.restore_chunk(chunk, store.as_ref()).expect("restore");
    assert!(
        vm.chunks
            .get(chunk)
            .and_then(|entry| entry.as_resident())
            .is_some()
    );
    assert_eq!(run(&mut engine, "readG()"), "5");
    assert_eq!(run(&mut engine, "readG()"), "5");
}

#[test]
fn evicted_chunks_do_not_loop_through_pressure_rounds() {
    let (mut engine, store) = engine_with_store();
    run(&mut engine, "function steady() { return 1 } steady()");
    let vm = &mut engine.realm_mut().vm;
    let chunk = global_chunk(vm, "steady");
    evict(vm, chunk, store.as_ref());
    assert!(vm.chunks.get(chunk).unwrap().as_resident().is_none());
    assert!(matches!(
        restore_chunk(&mut vm.chunks, chunk, store.as_ref()),
        Ok(())
    ));
    for _ in 0..4 {
        assert!(!vm.evict_chunk_round(chunk, store.as_ref()).expect("round"));
    }
    assert!(vm.evict_chunk_round(chunk, store.as_ref()).expect("round"));
}

#[test]
fn a_vm_without_a_store_behaves_as_before() {
    let mut engine = Engine::new().expect("engine");
    run(&mut engine, "function kept() { return 3 } kept()");
    let first = engine.realm().vm.chunks.len();
    run(&mut engine, "var x = 1; x + 1");
    let chunk = {
        let vm = &mut engine.realm_mut().vm;
        assert!(vm.chunks.len() >= first);
        for index in 1..=vm.chunks.len() {
            let Some(raw) = NonZeroU32::new(index as u32) else {
                break;
            };
            let id = ChunkId::new(raw);
            assert!(
                vm.chunks.get(id).is_none_or(|chunk| {
                    chunk.as_resident().is_some() || matches!(chunk.storage, ChunkStorage::Freed(_))
                }),
                "nothing may be evicted without a store"
            );
        }
        let chunk = global_chunk(vm, "kept");
        let store = MemStore::default();
        assert!(vm.evict_chunk(chunk, &store).expect("evict"));
        chunk
    };
    let error = engine.eval_script("kept()").expect_err("no store");
    assert_eq!(error.message, "chunk is not resident");
    let vm = &mut engine.realm_mut().vm;
    assert!(!vm.load_chunk(chunk).expect("load"));
    assert_eq!(run(&mut engine, "1 + 1"), "2");
}

fn swapped_meta(key: [u64; 2], bytes: &[u8], roots: Vec<Value>) -> SwappedChunk {
    SwappedChunk {
        key: 1,
        byte_len: bytes.len() as u32,
        digest: crate::compiler::swap::chunk_digest(key, bytes),
        roots: roots.into_boxed_slice(),
        atoms: Vec::<Atom>::new().into_boxed_slice(),
        children: Vec::<ChunkId>::new().into_boxed_slice(),
        name: Atom::INVALID,
        inferred_name: Atom::INVALID,
        length: 0,
        flags: 0,
        source_id: 0,
        source_span: Default::default(),
    }
}

fn forged_chunk(vm: &mut Vm, bytes: Vec<u8>, roots: Vec<Value>) -> ChunkId {
    let id = vm
        .chunks
        .push(VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        }));
    let meta = swapped_meta(vm.chunks.swap_key(), &bytes, roots);
    vm.chunks.get_mut(id).expect("chunk").storage = ChunkStorage::Swapped(Box::new(meta));
    id
}

fn restore_forged(vm: &mut Vm, body: ChunkBody, roots: Vec<Value>) -> Result<(), JsError> {
    let bytes = serialize_chunk(&body);
    let store = StaticStore(bytes.clone());
    let id = forged_chunk(vm, bytes, roots);
    restore_chunk(&mut vm.chunks, id, &store)
}

#[test]
fn restore_rejects_constants_that_are_not_roots_or_not_valid() {
    let mut vm = Vm::new();
    let code: Box<[u32]> = Box::from([encode_abx(Opcode::Return, 0, 0)]);
    let text = Value::from_string(vm.heap.strings.intern_str("swapped"));
    let body = |pieces: Vec<Value>| ChunkBody {
        code: code.clone(),
        consts: pieces,
        ..ChunkBody::default()
    };

    let error = restore_forged(&mut vm, body(vec![text]), Vec::new()).expect_err("not a root");
    assert_eq!(error.kind, ErrorKind::InternalError);
    assert_eq!(error.message, "swapped chunk constant is not a root");

    let error =
        restore_forged(&mut vm, body(vec![Value::DEAD_POISON]), Vec::new()).expect_err("dead");
    assert_eq!(error.kind, ErrorKind::InternalError);

    let nan = Value::from_bits(0x7FF8_0000_0000_0001);
    let error = restore_forged(&mut vm, body(vec![nan]), Vec::new()).expect_err("nan bits");
    assert_eq!(error.kind, ErrorKind::InternalError);

    restore_forged(&mut vm, body(vec![text]), vec![text]).expect("root restores");
    let nan = Value::from_bits(crate::value::CANON_NAN);
    restore_forged(&mut vm, body(vec![nan]), Vec::new()).expect("canonical nan restores");
}

#[test]
fn verify_rejects_code_that_does_not_end_and_a_bad_body_start() {
    let mut body = ChunkBody {
        max_regs: 1,
        code: Box::from([encode_abx(Opcode::Mov, 0, 0)]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&body).is_err());
    body.code = Box::from([encode_abx(Opcode::Return, 0, 0)]);
    verify_chunk(&body).expect("returning code verifies");
    body.set_body_start(body.code.len() as u32);
    assert!(verify_chunk(&body).is_err());
    body.set_body_start(1);
    assert!(verify_chunk(&body).is_err());
    body.set_body_start(0);
    verify_chunk(&body).expect("body start zero verifies");
}

#[test]
fn verify_rejects_a_switch_jump_before_the_code() {
    let mut body = ChunkBody {
        max_regs: 1,
        consts: vec![Value::from_i32(1), Value::from_i32(0), Value::from_i32(0)],
        code: Box::from([
            encode_abx(Opcode::Switch, 0, 0),
            0,
            encode_sjx(Opcode::Jmp, 1),
            encode_sjx(Opcode::Jmp, 0),
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    verify_chunk(&body).expect("switch verifies");
    body.code[2] = encode_sjx(Opcode::Jmp, -10);
    assert!(verify_chunk(&body).is_err());
}

#[test]
fn verify_rejects_unbounded_span_runs() {
    let run_table = SpanTable {
        words: 1,
        origin: 0,
        runs: vec![3, 5, 0].into(),
    };
    assert!(run_table.unpack().is_empty());
    let body = ChunkBody {
        max_regs: 1,
        code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
        spans: run_table,
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&body).is_err());
    let decoded = deserialize_chunk(&serialize_chunk(&body)).expect("decode");
    assert!(verify_chunk(&decoded).is_err());
}

const STRESS_STATEMENTS: &[&str] = &[
    "const double = (n) => () => n * 2; 0",
    "var a = double(21); 0",
    "class Base { constructor(v) { this.v = v } value() { return this.v } } 0",
    "class Sub extends Base { constructor(v) { super(v + 1) } value() { return super.value() + 1 } } 0",
    "var sub = new Sub(10); 0",
    "function* gen(limit) { let total = 0; for (let i = 0; i < limit; i++) total += yield i; return total } 0",
    "var g = gen(3); 0",
    "var genOut = [g.next().value, g.next(5).value, g.next(6).value, g.next(7).value].join(','); 0",
    "async function af(x) { const y = await Promise.resolve(x); return y + 1 } 0",
    "var asyncOut = ''; af(4).then((v) => { asyncOut = String(v) }); 0",
    "const total = [a(), sub.value(), genOut, asyncOut].join('|'); 0",
];

fn run_stress(evicting: bool) -> (String, usize) {
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemStore::default());
    let first = {
        let vm = &mut engine.realm_mut().vm;
        vm.set_code_store(store.clone());
        vm.chunks.len()
    };
    let mut out = Vec::new();
    let mut evicted = 0usize;
    for statement in STRESS_STATEMENTS {
        out.push(run(&mut engine, statement));
        if evicting {
            let vm = &mut engine.realm_mut().vm;
            let count = vm.chunks.len();
            for raw in (first as u32 + 1)..=count as u32 {
                let Some(raw) = NonZeroU32::new(raw) else {
                    break;
                };
                let chunk = ChunkId::new(raw);
                if vm.evict_chunk(chunk, store.as_ref()).expect("evict") {
                    evicted += 1;
                }
            }
        }
    }
    out.push(run(&mut engine, "total"));
    (out.join("|"), evicted)
}

#[test]
fn evicting_every_chunk_after_each_statement_keeps_the_result() {
    let (plain, _) = run_stress(false);
    let (evicting, evicted) = run_stress(true);
    assert!(evicted > 0, "no chunk was evicted");
    assert_eq!(evicting, plain);
    assert!(plain.ends_with("42|12|0,1,2,18|5"), "{plain}");
}

#[test]
fn verify_rejects_a_suspend_that_keeps_more_registers_than_the_chunk_has() {
    let await_chunk = |src: u8, in_use: u8| ChunkBody {
        max_regs: 2,
        code: vec![
            encode_abx(Opcode::Ext, ExtOp::Await as u8, 0),
            u32::from(src) | (u32::from(in_use) << 8),
            encode_abx(Opcode::Return, 0, 0),
        ]
        .into(),
        ..ChunkBody::default()
    };
    verify_chunk(&await_chunk(1, 2)).expect("in use within the chunk");
    assert!(
        verify_chunk(&await_chunk(1, 3)).is_err(),
        "in use beyond the chunk"
    );
    assert!(
        verify_chunk(&await_chunk(2, 2)).is_err(),
        "source register beyond the chunk"
    );
}
