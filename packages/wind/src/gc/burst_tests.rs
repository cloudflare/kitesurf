// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a burst of garbage leaves behind. These tests count the room in all lists of the heap, as
//! the bytes that are alive say nothing about it. The gc_zeal build never has any garbage.

use alloc::format;

use crate::builtins::promise::drain_microtasks;
use crate::heap::PromiseData;
use crate::host::HostHandle;
use crate::value::Value;
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

/// A page has 128 MiB for everything. Lists below 64 KiB stay as they are, and most of the
/// other ones disappear.
const LEFT: usize = 150_000;

fn run(vm: &mut Vm, source: &str) -> Value {
    let host = &mut DefaultHost;
    let result = vm.eval_source(source, host);
    let value = result.unwrap_or_else(|error| panic!("{source}: {error}"));
    drain_microtasks(vm, host, usize::MAX).expect("jobs");
    value
}

fn room(vm: &mut Vm) -> usize {
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.capacity_bytes()
}

/// The jobs come in batches, so most of them have finished when the next collection is due. The
/// e2e test `microtask-memory` does the same and looks at the allocator.
#[test]
fn finished_jobs_leave_no_room_behind() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let before = room(vm);
    let jobs = "var count = 0; const total = 50000, batch = 1000;
        const schedule = () => { for (let i = 0; i < batch; i++) Promise.resolve().then(() => {
            if (++count < total && count % batch === 0) schedule() }) };
        schedule(); 0";
    run(vm, jobs);
    let left = room(vm).saturating_sub(before);
    assert!(left < LEFT, "{left}");
    assert_eq!(run(vm, "count").as_i32(), Some(50_000));
}

#[test]
fn all_kinds_of_garbage_leave_no_room_behind() {
    for make in [
        "'item number ' + i",
        "[i, i + 1]",
        "[{ i }, `${i}`]",
        "() => i",
        "function () { return i }",
        "new Promise(() => {})",
        "Promise.resolve(i).then(() => i)",
        "(async () => { await i })()",
        "(function* () { yield i })()",
        "new Map([[i, i]])",
        "new Error('error number ' + i)",
        "new Proxy({}, {})",
        "new Uint8Array(4)",
        "Symbol(i)",
        "Object.defineProperty({}, 'x', { get() { return i } })",
        "((key) => { weak.set(key, i); return key })({})",
    ] {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        run(vm, "var list, weak = new WeakMap(); 0");
        let before = room(vm);
        let burst = format!("list = []; for (let i = 0; i < 30000; i++) list.push({make}); 0");
        // The second burst has to find its way around in a heap that was made smaller.
        for _ in 0..2 {
            run(vm, &burst);
            let largest = vm.heap.capacity_bytes() - before;
            run(vm, "list = null; 0");
            let left = room(vm).saturating_sub(before);
            assert!(left < LEFT, "{make}: {largest} then {left}");
            assert!(largest > 4 * LEFT, "{make}: {largest}");
        }
    }
}

#[test]
fn dead_wrappers_leave_no_room_behind_and_lead_to_a_collection_in_time() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let before = room(vm);
    let bytes = vm.heap.live_bytes();
    let mut made = 0;
    while vm.heap.live_bytes() < vm.heap.gc_threshold() {
        made += 1;
        vm.alloc_host_object(HostHandle::new(made), false);
    }
    assert_eq!(vm.heap.live_bytes() - bytes, made as usize * 96);
    let range = if cfg!(target_arch = "wasm32") {
        8_000..16_000
    } else {
        4_000..8_000
    };
    assert!(range.contains(&made), "{made}");
    let left = room(vm).saturating_sub(before);
    assert!(left < LEFT, "{left}");
    assert_eq!(vm.heap.live_bytes(), bytes);
}

/// A collection is due by what the garbage really takes. The records are most of a promise, and
/// twice as many of them would pile up if only its cell counted.
#[test]
fn values_count_with_the_slots_they_are_in() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    run(vm, "var list = new Array(1000).fill(null); 0");
    room(vm);
    let bytes = vm.heap.live_bytes();
    run(
        vm,
        "for (let i = 0; i < 1000; i++) list[i] = new Promise(() => {}); 0",
    );
    vm.collect_garbage(&mut DefaultHost);
    let inline_added = vm.heap.live_bytes() - bytes;
    assert_eq!(inline_added, 1000 * 32, "{inline_added}");
    run(
        vm,
        "for (let i = 0; i < 1000; i++) list[i] = Promise.reject(1); 0",
    );
    vm.collect_garbage(&mut DefaultHost);
    let added = vm.heap.live_bytes() - bytes;
    let each = 32 + size_of::<Option<PromiseData>>();
    assert!((1000 * each..1100 * each).contains(&added), "{added}");
}

/// What is alive keeps its address, and whatever comes next fills the gaps in front of it before
/// the heap grows again.
#[test]
fn a_heap_that_was_made_smaller_still_has_everything_that_is_alive() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let setup = "var list = [];
        const fill = () => { while (list.length < 20000) list.push([list.length, { a: 1 }]) };
        const intact = () => list.every((item, at) => item[0] === at && item[1].a === 1);
        fill(); 0";
    let before = room(vm);
    run(vm, setup);
    let largest = room(vm) - before;
    run(vm, "list.length = 200; 0");
    let left = room(vm) - before;
    assert!(left < LEFT && largest > 4 * LEFT, "{largest} then {left}");
    assert_eq!(run(vm, "intact()"), Value::TRUE);
    run(vm, "fill(); 0");
    room(vm);
    assert_eq!(run(vm, "intact() && list.length === 20000"), Value::TRUE);
}
