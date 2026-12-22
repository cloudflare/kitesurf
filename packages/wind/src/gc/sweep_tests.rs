// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Programs that go on between the end of marking and the moment when everything dead is freed.
//! Other tests do this too, because in test builds even a small sweep is not done at once.

use super::steps::{finish, start};
use super::young_tests::ZEAL;
use super::{collect, collect_young, mark_young};
use crate::heap::{Heap, ObjHeader, ObjectKind, SWEEP_STEP, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::value::{ObjectId, Value};

#[derive(Default)]
struct Hooks {
    swept: Vec<u32>,
}

impl HostHooks<()> for Hooks {
    fn on_host_object_swept(&mut self, handle: HostHandle) {
        self.swept.push(handle.raw());
    }
}

fn object(heap: &mut Heap) -> ObjectId {
    heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary))
}

/// Puts `number` in front of the chain, whose head is the only root.
fn push(heap: &mut Heap, number: i32) {
    let id = object(heap);
    if let Some(head) = heap.roots.pop() {
        assert!(heap.set_inline(id, 0, head));
    }
    assert!(heap.set_inline(id, 1, Value::from_i32(number)));
    heap.roots.push(Value::from_object(id));
}

fn numbers(heap: &Heap) -> Vec<i32> {
    let head = heap.roots.values().last().copied();
    let chain = core::iter::successors(head, |id| heap.get_inline(id.as_object()?, 0));
    let numbers = chain.filter_map(|id| {
        let id = id.as_object()?;
        assert!(heap.is_live(id));
        heap.get_inline(id, 1)?.as_i32()
    });
    numbers.collect()
}

/// Ends with marking, and leaves the sweep to later.
fn mark(heap: &mut Heap, full: bool, hooks: &mut Hooks) {
    if full {
        let limit = heap.live_bytes() * 2;
        start(heap, &[], limit);
        finish(heap, &[], hooks);
    } else {
        mark_young(heap, &[], hooks);
    }
    assert!(heap.is_sweeping());
}

#[test]
fn a_large_sweep_ends_in_steps_and_the_heap_does_not_grow() {
    if ZEAL {
        return;
    }
    for full in [true, false] {
        let mut heap = Heap::new();
        let hooks = &mut Hooks::default();
        let mut dead = Vec::new();
        for index in 0..200_000 {
            match index % 4 {
                0 => push(&mut heap, index / 4),
                _ => dead.push(object(&mut heap)),
            }
        }
        let mut at_once = heap.clone();
        match full {
            true => collect(&mut at_once, &[], hooks),
            false => collect_young(&mut at_once, &[], hooks),
        };
        mark(&mut heap, full, hooks);
        assert!(!dead.iter().any(|&id| heap.is_live(id)));
        let (size, pages) = (heap.live_bytes(), heap.page_class.len());
        let (mut number, mut steps) = (50_000, 0);
        while heap.is_sweeping() {
            push(&mut heap, number);
            number += 1;
            for _ in 0..9 {
                object(&mut heap);
            }
            assert!(heap.live_bytes() <= size);
            if heap.live_bytes() >= heap.gc_threshold() {
                heap.sweep_step();
                steps += 1;
            }
        }
        assert!(steps >= 3, "{steps}");
        assert!(heap.longest_sweep_step() < SWEEP_STEP + 1000);
        assert_eq!(heap.page_class.len(), pages);
        assert_eq!(heap.gc_threshold(), at_once.gc_threshold());
        assert_eq!(heap.miscounted(), []);
        assert!(numbers(&heap).into_iter().eq((0..number).rev()));
        collect(&mut heap, &[], hooks);
        assert_eq!(heap.object_count(), number as usize);
    }
}

/// An embedder finds its wrappers in a table of its own, so it has to hear about dead ones at
/// once, and only once. Nothing else that is dead may look alive to it either.
#[test]
fn the_embedder_hears_of_dead_wrappers_before_the_sweep() {
    if ZEAL {
        return;
    }
    for full in [true, false] {
        let mut heap = Heap::new();
        let mut hooks = Hooks::default();
        let mut wrappers = Vec::new();
        for handle in 1..=100 {
            let mut header = ObjHeader::new(ObjectKind::Host);
            header.payload = handle;
            let id = heap.alloc_object(SlabClass::Class1, header);
            heap.watch(id);
            wrappers.push((id, handle % 2 == 0));
            if handle % 2 == 0 {
                heap.roots.push(Value::from_object(id));
            }
            wrappers.push((object(&mut heap), false));
        }
        mark(&mut heap, full, &mut hooks);
        let expected: Vec<u32> = (1..=100).step_by(2).collect();
        assert_eq!(hooks.swept, expected);
        for &(id, is_alive) in &wrappers {
            assert_eq!(heap.is_live(id), is_alive, "{id:?}");
        }
        heap.complete_sweep();
        assert_eq!(heap.object_count(), 50);
        collect(&mut heap, &[], &mut hooks);
        assert_eq!((hooks.swept.len(), heap.object_count()), (50, 50));
    }
}
