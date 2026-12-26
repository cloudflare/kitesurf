// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The table of chunks on its own. What keeps code alive in real programs is tested with the
//! VM, in `vm::code`.

use core::cell::RefCell;
use std::sync::Arc;

use super::{ChunkBody, ChunkId};
use crate::DefaultHost;
use crate::compiler::bytecode::{Opcode, encode_abx};
use crate::compiler::{evict_chunk, restore_chunk};
use crate::counters::{Event, total};
use crate::host::CodeStore;
use crate::heap::SlabClass;
use crate::value::ShapeId;
use crate::vm::{CallFrame, Vm};

fn push(vm: &mut Vm) -> ChunkId {
    vm.chunks.push(ChunkBody::default())
}

fn parent_of(vm: &mut Vm, children: &[ChunkId]) -> ChunkId {
    vm.chunks.push(ChunkBody {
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
    })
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
        arena.push_lazy_with_text(i, crate::error::Span::default());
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
        let ids = (0..vm.chunks.len()).map(ChunkId::from_index);
        let chunks = ids.filter_map(|id| vm.chunks.get(id));
        let urls: Vec<_> = chunks
            .filter_map(|chunk| chunk.source_url.as_ref())
            .collect();
        assert_eq!(urls.len(), 4, "lazy: {lazy}");
        assert!(urls.iter().all(|other| Arc::ptr_eq(other, urls[0])));
        assert_eq!(&**urls[0], url);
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
