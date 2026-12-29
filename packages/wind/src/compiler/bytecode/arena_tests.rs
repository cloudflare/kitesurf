// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The table of chunks on its own. What keeps code alive in real programs is tested with the
//! VM, in `vm::code`.

use core::cell::RefCell;
use std::sync::Arc;
use alloc::format;
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::ChunkId;
use crate::DefaultHost;
use crate::compiler::bytecode::{
    ChunkArena, ChunkBody, Opcode, VerifiedChunkBody, encode_abx, source_text_from_str,
};
use crate::compiler::lazy_store::LazyStore;
use crate::compiler::{evict_chunk, evict_chunk_round, restore_chunk};
use crate::counters::{Event, total};
use crate::host::CodeStore;
use crate::heap::SlabClass;
use crate::value::{ShapeId, Value};
use crate::vm::{CallFrame, Vm};

fn push(vm: &mut Vm) -> ChunkId {
    vm.chunks
        .push(VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        }))
}

fn parent_of(vm: &mut Vm, children: &[ChunkId]) -> ChunkId {
    vm.chunks
        .push(VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            cold: ChunkBody::pack_cold(
                Vec::new(),
                Box::default(),
                children.to_vec(),
                Box::default(),
                Box::default(),
                0,
            ),
            ..ChunkBody::default()
        }))
}

fn collect(vm: &mut Vm) -> usize {
    vm.collect_garbage(&mut DefaultHost).chunks_freed
}

fn is_there(vm: &Vm, id: ChunkId) -> bool {
    vm.chunks
        .get(id)
        .is_some_and(|chunk| chunk.as_resident().is_some())
}

#[test]
fn freed_numbers_are_used_again_in_the_order_that_was_foretold() {
    let mut vm = Vm::new();
    let ids: Vec<ChunkId> = (0..6).map(|_| push(&mut vm)).collect();
    vm.chunks.hold(ids[0]);
    vm.chunks.hold(ids[3]);
    assert_eq!(collect(&mut vm), 4);
    assert_eq!((vm.chunks.len(), vm.chunks.used_len()), (4, 2));
    let foretold: Vec<ChunkId> = (0..4).map(|count| vm.chunks.upcoming(count)).collect();
    assert_eq!(foretold, [ids[1], ids[2], ids[4], ids[5]]);
    for _ in 0..2 {
        let mark = vm.chunks.mark();
        let pushed: Vec<ChunkId> = (0..4).map(|_| push(&mut vm)).collect();
        assert_eq!(pushed, foretold);
        assert_eq!(vm.chunks.since(mark), pushed);
        vm.chunks.truncate(mark);
        assert_eq!((vm.chunks.len(), vm.chunks.used_len()), (4, 2));
    }
    assert_eq!(collect(&mut vm), 0);
}

#[test]
fn code_of_a_page_never_takes_the_place_of_a_builtin() {
    let mut vm = Vm::new();
    let (first, last) = (push(&mut vm), push(&mut vm));
    vm.chunks.hold(last);
    assert_eq!(collect(&mut vm), 1);
    assert_eq!(vm.chunks.upcoming(0), first);
    vm.chunks.mark_builtins();
    let own = push(&mut vm);
    assert!(vm.chunks.is_builtin(last) && !vm.chunks.is_builtin(own));
    assert_eq!(collect(&mut vm), 1);
    assert!(is_there(&vm, last) && !is_there(&vm, own));
}

#[test]
fn a_chunk_keeps_its_children_but_not_its_parent() {
    let mut vm = Vm::new();
    let leaf = push(&mut vm);
    let middle = parent_of(&mut vm, &[leaf]);
    let root = parent_of(&mut vm, &[middle, leaf]);
    vm.chunks.hold(middle);
    assert_eq!(collect(&mut vm), 1);
    assert!(is_there(&vm, middle) && is_there(&vm, leaf) && !is_there(&vm, root));
}

/// The code of a generator for its parameters runs in a frame whose closure has other code. A
/// frame has to keep what it runs by itself.
#[test]
fn a_running_frame_keeps_its_code() {
    let mut vm = Vm::new();
    let child = push(&mut vm);
    let chunk = parent_of(&mut vm, &[child]);
    let object = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    vm.frames.push(CallFrame::new(
        chunk,
        object.as_object().expect("object"),
        0,
        0,
        0,
        0,
        0,
        u16::MAX,
        0,
        0,
        0,
        0,
    ));
    assert_eq!(collect(&mut vm), 0);
    vm.frames.pop();
    assert_eq!(collect(&mut vm), 2);
}

/// A page with much code must not pay for it more than once per collection, no matter how many
/// functions and other chunks refer to the same one.
#[test]
fn a_collection_visits_each_chunk_once() {
    const GROUPS: usize = 500;
    const CHILDREN: usize = 99;
    let mut vm = Vm::new();
    for _ in 0..GROUPS {
        let mut children: Vec<ChunkId> = (0..CHILDREN).map(|_| push(&mut vm)).collect();
        children.extend_from_within(..);
        let parent = parent_of(&mut vm, &children);
        vm.chunks.hold(parent);
        vm.chunks.hold(parent);
    }
    assert_eq!(vm.chunks.len(), 50_000);
    for _ in 0..2 {
        let before = total(Event::CodeVisit);
        assert_eq!(collect(&mut vm), 0);
        assert_eq!(total(Event::CodeVisit) - before, 50_000);
    }
}

#[derive(Default)]
struct Store {
    entries: RefCell<Vec<Vec<u8>>>,
    released: RefCell<Vec<u32>>,
}

impl CodeStore for Store {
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

#[test]
fn an_evicted_chunk_keeps_its_children() {
    let (mut vm, store) = (Vm::new(), Store::default());
    let child = push(&mut vm);
    let parent = parent_of(&mut vm, &[child]);
    vm.chunks.hold(parent);
    assert!(evict_chunk(&mut vm.chunks, &[], parent, &store).expect("evict"));
    assert_eq!(collect(&mut vm), 0);
    restore_chunk(&mut vm.chunks, parent, &store).expect("restore");
    assert!(is_there(&vm, parent) && is_there(&vm, child));
}

#[test]
fn the_store_drops_code_whose_chunk_was_freed() {
    let (mut vm, store) = (Vm::new(), Store::default());
    let (gone, kept) = (push(&mut vm), push(&mut vm));
    vm.chunks.hold(kept);
    assert!(evict_chunk(&mut vm.chunks, &[], gone, &store).expect("evict"));
    assert_eq!(collect(&mut vm), 1);
    assert!(restore_chunk(&mut vm.chunks, gone, &store).is_err());
    assert_eq!(*store.released.borrow(), [1]);
    assert!(!evict_chunk(&mut vm.chunks, &[], gone, &store).expect("evict nothing"));
    assert!(evict_chunk(&mut vm.chunks, &[], kept, &store).expect("evict"));
    assert_eq!(*store.released.borrow(), [1]);
}

#[test]
fn chunk_arena_grows_by_quarter_above_1024() {
    let mut arena = super::ChunkArena::new();
    for i in 0..2_050u32 {
        arena.push_lazy(i);
    }
    assert_eq!(arena.len(), 2_050);
    assert!(
        arena.chunks.capacity() < 3_000,
        "{}",
        arena.chunks.capacity()
    );
}

#[test]
fn all_functions_of_a_script_share_its_url() {
    for lazy in [false, true] {
        let mut engine = crate::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        if lazy {
            vm.enable_lazy_compilation_forced();
        }
        let source = "function outer() { return () => () => 1 } outer()()()";
        let url = "https://example.test/app.js";
        vm.eval_source_named(&mut DefaultHost, source, Some(url))
            .expect("script");
        let urls: Vec<_> = (0..vm.chunks.len())
            .map(ChunkId::from_index)
            .filter_map(|id| vm.chunk_source_url_arc(id))
            .collect();
        assert_eq!(urls.len(), 4, "lazy: {lazy}");
        assert!(urls.iter().all(|other| Arc::ptr_eq(other, &urls[0])));
        assert_eq!(&*urls[0], url);
    }
}

#[test]
fn reused_compiler_and_parser_scratch_survives_errors_classes_and_gc() {
    let mut engine = crate::Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script("(function () { var a = 1; return a + 1; })()")
            .expect("small eval"),
        "2"
    );
    assert!(engine.eval_script("var = ;").is_err());
    let class_source = "var C = class { m() { return 1; } \u{e9}() { return 2; } }; new C().m() + ',' + new C().\u{e9}()";
    assert_eq!(engine.eval_script(class_source).expect("class"), "1,2");
    assert_eq!(
        engine
            .eval_script("new Function('a', 'return a * 2')(4)")
            .expect("new Function"),
        "8"
    );
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("(function () { var a = 2; return a + 3; })()")
            .expect("small eval again"),
        "5"
    );
    assert_eq!(
        engine.eval_script(class_source).expect("class again"),
        "1,2"
    );
}

#[test]
fn named_freed_chunk_keeps_source_until_error_is_collected() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let vm = &mut engine.realm_mut().vm;
    let url = "https://example.test/freed.js";
    let src = "(function boom() { return new Error('x'); })()";
    let err_val = vm
        .eval_source_named(&mut DefaultHost, src, Some(url))
        .expect("eval");
    let base = vm.enter_roots();
    vm.root_temp(err_val);
    assert!(vm.collect_garbage(&mut DefaultHost).chunks_freed > 0);
    let boom_id = (0..vm.chunks.len())
        .map(ChunkId::from_index)
        .find(|&id| {
            matches!(
                vm.chunks.get(id).map(|chunk| &chunk.storage),
                Some(crate::compiler::bytecode::ChunkStorage::Freed(_))
            ) && vm.chunk_source_url(id) == Some(url)
        })
        .expect("freed boom chunk");
    let weak = Arc::downgrade(&vm.chunk_script_source(boom_id).expect("freed source"));
    assert!(weak.strong_count() > 0);
    let stack_atom = vm.atoms.intern("stack");
    let stack_val = crate::vm::property::get_property(vm, &mut DefaultHost, err_val, stack_atom)
        .expect("stack");
    let stack_str = vm
        .heap
        .strings
        .to_rust_string_lossy(stack_val.as_string().expect("stack string"));
    assert!(
        stack_str.contains("boom (https://example.test/freed.js:1:"),
        "{stack_str}"
    );
    vm.exit_roots(base);
    let stats = vm.collect_garbage(&mut DefaultHost);
    assert_eq!(stats.chunks_freed, 0);
    assert!(vm.chunk_source_url(boom_id).is_none());
    assert!(vm.chunk_script_source(boom_id).is_none());
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(weak.strong_count(), 0);
}

#[test]
fn swapped_chunk_preserves_source_text_and_url_and_overflow_source_id() {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let store = Store::default();
    let url = "https://example.test/swap.js";
    vm.eval_source_named(
        &mut DefaultHost,
        "function f(x) { return x + 1; } f(1); 0",
        Some(url),
    )
    .expect("eval");
    let f_atom = vm.atoms.intern("f");
    let f_id = (0..vm.chunks.len())
        .map(ChunkId::from_index)
        .find(|&id| vm.chunk_name(id) == f_atom)
        .expect("f chunk");
    assert!(evict_chunk(&mut vm.chunks, &[], f_id, &store).expect("evict"));
    assert!(matches!(
        vm.chunks.get(f_id).expect("chunk").storage,
        crate::compiler::bytecode::ChunkStorage::Swapped(_)
    ));
    assert_eq!(
        vm.chunk_source_text(f_id),
        Some("function f(x) { return x + 1; }")
    );
    assert_eq!(vm.chunk_source_url(f_id), Some(url));
    restore_chunk(&mut vm.chunks, f_id, &store).expect("restore");
    assert_eq!(
        vm.chunk_source_text(f_id),
        Some("function f(x) { return x + 1; }")
    );
    assert_eq!(vm.chunk_source_url(f_id), Some(url));
    for _ in 0..4 {
        assert!(!evict_chunk_round(&mut vm.chunks, &[], f_id, &store).expect("round"));
    }
    assert!(evict_chunk_round(&mut vm.chunks, &[], f_id, &store).expect("round"));
    let mut arena = super::ChunkArena::new();
    let id = arena.push(VerifiedChunkBody::verified_for_test(ChunkBody {
        code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
        ..ChunkBody::default()
    }));
    arena.set_chunk_source_id(id, 70_000);
    assert_eq!(arena.source_id_of(id), 70_000);
    assert_eq!(
        arena.get(id).unwrap().as_resident().unwrap().source_id,
        u16::MAX
    );
    arena.set_chunk_source_id(id, 1);
    assert_eq!(arena.source_id_of(id), 1);
}

#[test]
fn explicit_class_constructor_inside_lazy_function_preserves_class_to_string() {
    for lazy in [false, true] {
        let mut engine = crate::Engine::new().expect("engine");
        if lazy {
            engine.realm_mut().vm.enable_lazy_compilation_forced();
        }
        let source = "function make() { class C { constructor(a) { this.a = a; } m() { return this.a; } } return C; }\n\
            var K = make();\n\
            [K.toString(), new K(9).m(), K.toString()].join('|')";
        assert_eq!(
            engine.eval_script(source).expect("class"),
            "class C { constructor(a) { this.a = a; } m() { return this.a; } }|9|class C { constructor(a) { this.a = a; } m() { return this.a; } }",
            "lazy: {lazy}"
        );
    }
}

#[test]
fn code_stats_counts_each_held_source_text_once_including_lazy() {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    vm.enable_lazy_compilation(crate::vm::Vm::DEFAULT_LAZY_MIN_BYTES);
    vm.collect_garbage(&mut DefaultHost);
    let before = vm.code_stats();
    let script = format!(
        "function eagerFn() {{ return 1; }} \
         function lazyFn() {{ /* {} */ return 2; }} eagerFn()",
        " ".repeat(400)
    );
    let value = vm
        .eval_source_named(&mut DefaultHost, &script, None)
        .expect("eval script");
    assert_eq!(value, Value::from_i32(1));
    assert_eq!(vm.lazy_mem_stats().live_entries, 1);
    let after_script = vm.code_stats();
    assert_eq!(after_script.source_texts - before.source_texts, 1);
    assert_eq!(
        after_script.source_bytes - before.source_bytes,
        script.len()
    );

    let dyn_body = format!("/* {} */ return 42;", "x".repeat(5_000));
    let dyn_source_len = "(function (\n) {\n".len() + dyn_body.len() + "\n})".len();
    let dyn_script = format!("var dynFn = new Function('{dyn_body}'); 0");
    vm.eval_source_named(&mut DefaultHost, &dyn_script, None)
        .expect("eval dynamic function");
    let immediate = vm.code_stats();
    assert!(immediate.source_bytes - before.source_bytes >= script.len() + dyn_source_len);
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(vm.lazy_mem_stats().live_entries, 2);
    let after_dyn = vm.code_stats();
    assert_eq!(after_dyn.source_texts - before.source_texts, 2);
    assert_eq!(
        after_dyn.source_bytes - before.source_bytes,
        script.len() + dyn_source_len
    );

    let ran = vm
        .eval_source_named(&mut DefaultHost, "lazyFn() + dynFn()", None)
        .expect("call lazy functions");
    assert_eq!(ran, Value::from_i32(44));
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(vm.lazy_mem_stats().live_entries, 0);
    let after_run = vm.code_stats();
    assert_eq!(after_run.source_texts - before.source_texts, 2);
    assert_eq!(
        after_run.source_bytes - before.source_bytes,
        script.len() + dyn_source_len
    );

    let eager_atom = vm.atoms.intern("eagerFn");
    let lazy_atom = vm.atoms.intern("lazyFn");
    let ids: Vec<ChunkId> = (0..vm.chunks.len())
        .map(ChunkId::from_index)
        .filter(|&id| {
            let name = vm.chunk_name(id);
            (name == eager_atom || name == lazy_atom)
                && matches!(
                    vm.chunks.get(id).map(|chunk| &chunk.storage),
                    Some(crate::compiler::bytecode::ChunkStorage::Resident(_))
                )
        })
        .collect();
    assert_eq!(ids.len(), 2);
    let store = Store::default();
    for id in ids {
        assert!(evict_chunk(&mut vm.chunks, &[], id, &store).expect("evict"));
    }
    let after_evict = vm.code_stats();
    assert_eq!(after_evict.source_texts - before.source_texts, 2);
    assert_eq!(
        after_evict.source_bytes - before.source_bytes,
        script.len() + dyn_source_len
    );

    vm.eval_source_named(&mut DefaultHost, "eagerFn = lazyFn = dynFn = null;", None)
        .expect("drop functions");
    vm.collect_garbage(&mut DefaultHost);
    let after_gc = vm.code_stats();
    assert_eq!(after_gc.source_texts, before.source_texts);
    assert_eq!(after_gc.source_bytes, before.source_bytes);
}

#[test]
fn source_stats_deduplicates_shared_arc_and_skips_url_only_slots() {
    let mut arena = ChunkArena::new();
    let mut lazy = LazyStore::default();
    let shared = source_text_from_str("function a(){} function b(){}");
    let lazy_only = source_text_from_str("function c() { return 3; }");
    let dead = source_text_from_str("unused");
    arena.alloc_source(Some(Arc::clone(&shared)), None);
    arena.alloc_source(Some(Arc::clone(&shared)), None);
    arena.alloc_source(None, Some(Arc::from("https://example.test/url-only.js")));
    let shared_id = lazy.add_script(Arc::clone(&shared));
    lazy.scripts[shared_id as usize]
        .as_mut()
        .expect("script")
        .live = 1;
    lazy.add_script(dead);
    let lazy_only_id = lazy.add_script(Arc::clone(&lazy_only));
    lazy.scripts[lazy_only_id as usize]
        .as_mut()
        .expect("script")
        .live = 1;
    assert_eq!(
        arena.source_stats(&lazy),
        (2, shared.len() + lazy_only.len())
    );
}
