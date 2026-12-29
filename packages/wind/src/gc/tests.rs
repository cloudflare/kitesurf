// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for rooting, mark-sweep, ephemerons, weak refs, and gray graphs.

use alloc::{format, vec};
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::weak::take_ephemeron_visits;
use super::{RootScope, collect};
use crate::heap::{
    ClosureData, ElementsKind, FinalizationRegistration, FinalizationRegistryData, Heap, ObjHeader,
    ObjectKind, Phase, PromiseData, Reaction, SlabClass, SparseElements, UpvalueCell, WeakMapData,
    WeakRefData, PAGE_GRANULES,
};
use crate::heap::promise::Reactions;
use crate::host::{HostHandle, HostHooks, NoopHostHooks};
use crate::value::{ObjectId, SymbolId, Value};

fn plain(kind: ObjectKind) -> ObjHeader {
    ObjHeader::new(kind)
}

fn alloc_rooted(scope: &mut RootScope<'_>, class: SlabClass, header: ObjHeader) -> ObjectId {
    let raw = scope.heap_mut().alloc_object(class, header);
    scope.root_obj(raw)
}

fn alloc_rooted_standalone(heap: &mut Heap, header: ObjHeader) -> ObjectId {
    let mut scope = RootScope::new(heap);
    scope.heap_mut().alloc_object(SlabClass::Class0, header)
}

fn alloc_plain(scope: &mut RootScope<'_>) -> ObjectId {
    alloc_rooted(scope, SlabClass::Class0, plain(ObjectKind::Ordinary))
}

fn alloc_map(scope: &mut RootScope<'_>, entries: &[(Value, Value)]) -> ObjectId {
    let raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData {
        entries: entries.iter().copied().collect(),
        ..WeakMapData::default()
    });
    let mut header = ObjHeader::new(ObjectKind::WeakMap);
    header.payload = u64::from(raw);
    alloc_rooted(scope, SlabClass::Class0, header)
}

fn map_entries(heap: &Heap, map: ObjectId) -> usize {
    let raw = heap.header(map).payload as u32;
    heap.weak_maps
        .get_raw(raw)
        .map_or(0, |data| data.entries.len())
}

#[test]
fn root_scope_pushes_and_pops_frames_on_drop() {
    let mut heap = Heap::new();
    assert!(heap.roots.is_empty());
    {
        let mut scope = RootScope::new(&mut heap);
        assert_eq!(scope.depth(), 0);
        let value = scope.root_val(Value::from_i32(4));
        let object = {
            let raw = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, plain(ObjectKind::Ordinary));
            scope.root_obj(raw)
        };
        assert_eq!(object.raw(), PAGE_GRANULES);
        assert_eq!(scope.depth(), 2);
        let value_again = scope.root_val(value);
        assert_eq!(value_again, Value::from_i32(4));
        assert_eq!(scope.heap().roots.len(), 3);
        let inner = RootScope::new(scope.heap_mut());
        drop(inner);
        assert_eq!(scope.depth(), 3);
    }
    assert!(heap.roots.is_empty());
}

#[test]
fn unreachable_cycle_is_collected_and_rooted_objects_survive() {
    let mut heap = Heap::new();
    let (first, second) = {
        let mut scope = RootScope::new(&mut heap);
        let first = alloc_rooted(&mut scope, SlabClass::Class1, plain(ObjectKind::Ordinary));
        let second = alloc_rooted(&mut scope, SlabClass::Class1, plain(ObjectKind::Ordinary));
        assert!(
            scope
                .heap_mut()
                .set_inline(first, 0, Value::from_object(second))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(second, 0, Value::from_object(first))
        );
        (first, second)
    };
    let mut hooks = NoopHostHooks;
    let mut stats = collect(&mut heap, &[], &mut hooks);
    assert!(!heap.is_live(first));
    assert!(!heap.is_live(second));
    assert_eq!(stats.objects_freed, 2);
    assert_eq!(stats.objects_live, 0);
    assert_eq!(heap.live_bytes(), 0);
    let (kept, dropped) = {
        let mut scope = RootScope::new(&mut heap);
        let kept = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let dropped = alloc_rooted(&mut scope, SlabClass::Class1, plain(ObjectKind::Ordinary));
        (kept, dropped)
    };
    let root = Value::from_object(kept);
    stats = collect(&mut heap, &[root], &mut hooks);
    assert!(heap.is_live(kept));
    assert!(!heap.is_live(dropped));
    assert_eq!(stats.objects_freed, 1);
    assert_eq!(stats.objects_live, 1);
}

#[test]
fn strings_symbols_bigints_closures_and_upvalues_are_swept_and_marked() {
    let mut heap = Heap::new();
    let closure = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Closure));
    heap.roots.push(Value::from_object(closure));
    let keep_string = heap.alloc_latin1(b"keep");
    heap.roots.push(Value::from_string(keep_string));
    let dead_string = heap.alloc_latin1(b"dead");
    let description = heap.alloc_latin1(b"symbol-description");
    let symbol = heap.alloc_symbol(Some(description), false);
    heap.roots.push(Value::from_symbol(symbol));
    let bigint = heap.alloc_bigint(crate::bigint::BigInt::from(7));
    heap.roots.push(Value::from_bigint(bigint));
    let upvalue_string = heap.alloc_latin1(b"captured");
    let upvalue = heap.alloc_upvalue(UpvalueCell::closed(Value::from_string(upvalue_string)));
    let upvalues = heap.upval_lists.alloc_slice(&[upvalue]);
    let closure_index = heap.closures.alloc_raw(ClosureData {
        env: None,
        upvalues,
        home: None,
    });
    let mut header = heap.header(closure);
    header.payload = u64::from(closure_index);
    heap.set_header(closure, &header);
    let mut hooks = NoopHostHooks;
    let stats = collect(&mut heap, &[], &mut hooks);
    assert!(heap.strings.get(keep_string).is_some());
    assert!(heap.strings.get(dead_string).is_none());
    assert!(heap.strings.get(description).is_some());
    assert!(heap.strings.get(upvalue_string).is_some());
    assert!(heap.symbol(symbol).is_some());
    assert!(heap.bigint(bigint).is_some());
    assert!(heap.closures.get_raw(closure_index).is_some());
    assert_eq!(stats.strings_freed, 1);
    assert_eq!(stats.bigints_freed, 0);
    assert_eq!(stats.closures_freed, 0);
    while heap.roots.pop().is_some() {}
    let stats = collect(&mut heap, &[], &mut hooks);
    assert!(heap.strings.get(description).is_none());
    assert!(heap.strings.get(upvalue_string).is_none());
    assert!(heap.strings.get(keep_string).is_none());
    assert!(heap.symbol(symbol).is_none());
    assert!(heap.bigint(bigint).is_none());
    assert!(heap.closures.get_raw(closure_index).is_none());
    assert_eq!(stats.symbols_freed, 1);
    assert_eq!(stats.bigints_freed, 1);
    assert_eq!(stats.upvalues_freed, 1);
    assert_eq!(stats.closures_freed, 1);
    assert_eq!(stats.objects_freed, 1);
}

#[test]
fn weak_map_ephemeron_keeps_value_only_while_key_is_marked() {
    let mut heap = Heap::new();
    let (map, key, value) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let value = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let map = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        );
        (map, key, value)
    };
    let mut hooks = NoopHostHooks;
    let map_root = Value::from_object(map);
    let stats = collect(&mut heap, &[map_root], &mut hooks);
    assert!(heap.is_live(map));
    assert!(!heap.is_live(key));
    assert!(!heap.is_live(value));
    assert_eq!(stats.objects_freed, 2);
    let (map, key, value) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let value = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let map = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        );
        (map, key, value)
    };
    let roots = [Value::from_object(map), Value::from_object(key)];
    collect(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(map));
    assert!(heap.is_live(key));
    assert!(heap.is_live(value));
    collect(&mut heap, &[Value::from_object(map)], &mut hooks);
    assert!(heap.is_live(map));
    assert!(!heap.is_live(key));
    assert!(!heap.is_live(value));
}

#[test]
fn weak_ref_clears_dead_target_and_respects_keep_during_job() {
    let mut heap = Heap::new();
    let (weak, target) = {
        let mut scope = RootScope::new(&mut heap);
        let target = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let raw = scope.heap_mut().weak_refs.alloc_raw(WeakRefData {
            target: Some(Value::from_object(target)),
        });
        let mut header = ObjHeader::new(ObjectKind::WeakRef);
        header.payload = u64::from(raw);
        let weak = alloc_rooted(&mut scope, SlabClass::Class0, header);
        (weak, target)
    };
    heap.keep_alive_until_job_end(Value::from_object(target));
    let mut hooks = NoopHostHooks;
    collect(&mut heap, &[Value::from_object(weak)], &mut hooks);
    assert!(heap.is_live(target));
    assert_eq!(
        heap.weak_refs.get_raw(1).and_then(|data| data.target),
        Some(Value::from_object(target))
    );
    heap.clear_keep_during_job();
    collect(&mut heap, &[Value::from_object(weak)], &mut hooks);
    assert!(!heap.is_live(target));
    assert_eq!(heap.weak_refs.get_raw(1).and_then(|data| data.target), None);
}

#[test]
fn finalization_registry_queues_once_clears_dead_tokens_and_drops_dead_jobs() {
    let mut heap = Heap::new();
    let (registry, target, token, held) = {
        let mut scope = RootScope::new(&mut heap);
        let target = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let token = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let held = scope.heap_mut().alloc_latin1(b"held");
        scope.root_val(Value::from_string(held));
        let raw = scope
            .heap_mut()
            .finalization_registries
            .alloc_raw(FinalizationRegistryData {
                registrations: vec![FinalizationRegistration {
                    target: Value::from_object(target),
                    held: Value::from_string(held),
                    unregister_token: Value::from_object(token),
                }],
                ..FinalizationRegistryData::default()
            });
        let mut header = ObjHeader::new(ObjectKind::FinalizationRegistry);
        header.payload = u64::from(raw);
        let registry = alloc_rooted(&mut scope, SlabClass::Class0, header);
        (registry, target, token, held)
    };
    let mut hooks = NoopHostHooks;
    let roots = [Value::from_object(registry)];
    collect(&mut heap, &roots, &mut hooks);
    assert!(!heap.is_live(target));
    assert!(!heap.is_live(token));
    assert_eq!(heap.pending_finalizations, roots);
    let raw = heap.header(registry).payload as u32;
    let cell = heap
        .finalization_registries
        .get_raw(raw)
        .map(|r| r.ready[0]);
    assert_eq!(
        cell.map(|c| (c.target, c.unregister_token)),
        Some((Value::UNDEFINED, Value::UNDEFINED))
    );
    let stats = collect(&mut heap, &roots, &mut hooks);
    assert_eq!(stats.strings_freed, 0);
    assert!(heap.strings.get(held).is_some());
    assert_eq!(heap.pending_finalizations, roots);
    let stats = collect(&mut heap, &[], &mut hooks);
    assert!(!heap.is_live(registry));
    assert!(heap.pending_finalizations.is_empty());
    assert_eq!(stats.strings_freed, 1);
}

#[test]
fn host_objects_notify_hooks_when_swept() {
    struct RecordingHooks {
        swept: Vec<HostHandle>,
    }
    impl HostHooks<()> for RecordingHooks {
        fn on_host_object_swept(&mut self, handle: HostHandle) {
            self.swept.push(handle);
        }
    }
    let mut heap = Heap::new();
    let host = alloc_rooted_standalone(&mut heap, {
        let mut header = ObjHeader::new(ObjectKind::Host);
        header.payload = 42;
        header
    });
    let mut hooks = RecordingHooks { swept: Vec::new() };
    let stats = collect(&mut heap, &[], &mut hooks);
    assert!(!heap.is_live(host));
    assert_eq!(stats.objects_freed, 1);
    assert_eq!(hooks.swept, vec![HostHandle::new(42)]);
}

#[test]
fn gray_graph_exports_unrooted_cycle_edges_and_host_handles() {
    let mut heap = Heap::new();
    {
        let mut scope = RootScope::new(&mut heap);
        let rooted = alloc_rooted(&mut scope, SlabClass::Class1, plain(ObjectKind::Ordinary));
        let gray_a = {
            let raw = scope
                .heap_mut()
                .alloc_object(SlabClass::Class2, plain(ObjectKind::Ordinary));
            scope.heap_mut().roots.push(Value::from_object(raw));
            raw
        };
        let gray_b = {
            let raw = scope
                .heap_mut()
                .alloc_object(SlabClass::Class2, plain(ObjectKind::Ordinary));
            scope.heap_mut().roots.push(Value::from_object(raw));
            raw
        };
        let mut host_header = ObjHeader::new(ObjectKind::Host);
        host_header.payload = 77;
        let host = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, host_header);
        assert!(
            scope
                .heap_mut()
                .set_inline(gray_a, 0, Value::from_object(gray_b))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(gray_a, 1, Value::from_object(rooted))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(gray_b, 0, Value::from_object(gray_a))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(gray_b, 1, Value::from_object(host))
        );
        scope.heap_mut().roots.pop();
        scope.heap_mut().roots.pop();
        let snapshot = scope.heap().export_gray_graph(&[gray_a]);
        assert_eq!(snapshot.gray_pins.len(), 1);
        assert_eq!(snapshot.gray_pins[0], (u64::from(gray_a.raw()), 0));
        assert_eq!(snapshot.edges.len(), 3);
        assert_eq!(snapshot.edges[0], vec![1]);
        assert_eq!(snapshot.edges[1], vec![0, 2]);
        assert_eq!(snapshot.edges[2], Vec::<usize>::new());
        assert_eq!(snapshot.owned[2], vec![77]);
        assert!(snapshot.owned[0].is_empty());
        let rooted_snapshot = scope.heap().export_gray_graph(&[rooted]);
        assert!(rooted_snapshot.gray_pins.is_empty());
        assert!(rooted_snapshot.edges.is_empty());
        let (pins, edges, owned) = snapshot.into_parts();
        assert_eq!(pins.len(), 1);
        assert_eq!(edges.len(), 3);
        assert_eq!(owned[2], vec![77]);
    }
}

#[test]
fn promise_data_values_are_traced() {
    let mut heap = Heap::new();
    let (roots, reaction, result) = {
        let mut scope = RootScope::new(&mut heap);
        let reaction = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let result = scope.heap_mut().alloc_latin1(b"promise-result");
        scope.root_val(Value::from_string(result));
        let mut reactions = Reactions::default();
        reactions.push(Reaction::Adopt(reaction));
        let phases = [
            Phase::Fulfilled(Value::from_string(result)),
            Phase::Pending(reactions),
        ];
        let roots = phases.map(|phase| {
            let raw = scope.heap_mut().promises.alloc_raw(PromiseData {
                phase,
                ..PromiseData::default()
            });
            let mut header = ObjHeader::new(ObjectKind::Promise);
            header.payload = u64::from(raw);
            Value::from_object(alloc_rooted(&mut scope, SlabClass::Class1, header))
        });
        (roots, reaction, result)
    };
    let mut hooks = NoopHostHooks;
    collect(&mut heap, &roots, &mut hooks);
    assert!(heap.strings.get(result).is_some());
    assert!(heap.is_live(reaction));
    let stats = collect(&mut heap, &[], &mut hooks);
    assert!(stats.strings_freed >= 1);
    assert!(stats.objects_freed >= 3);
}

#[test]
fn allocs_since_gc_resets_after_collection() {
    let mut heap = Heap::new();
    {
        let mut scope = RootScope::new(&mut heap);
        let raw = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, plain(ObjectKind::Ordinary));
        scope.root_obj(raw);
    }
    let mut hooks = NoopHostHooks;
    collect(&mut heap, &[], &mut hooks);
    assert_eq!(heap.allocs_since_gc(), [0; 5]);
}

#[cfg(feature = "gc_zeal")]
#[test]
fn unrooted_handle_is_poisoned_by_gc_zeal_allocation() {
    let mut heap = Heap::new();
    let mut outer = RootScope::new(&mut heap);
    // Keep two Class2 objects rooted on page 1 so freeing `stale` leaves the page non-empty
    // and keeps the final allocation on an odd count (eager young sweep in lazy_sweep_zeal).
    for _ in 0..2 {
        alloc_rooted(&mut outer, SlabClass::Class2, plain(ObjectKind::Ordinary));
    }
    let stale = {
        let mut scope = RootScope::new(outer.heap_mut());
        let id = alloc_rooted(&mut scope, SlabClass::Class2, plain(ObjectKind::Ordinary));
        assert!(scope.heap_mut().set_inline(id, 0, Value::from_i32(9)));
        id
    };
    let fresh = outer
        .heap_mut()
        .alloc_object(SlabClass::Class0, plain(ObjectKind::Ordinary));
    assert!(outer.heap().is_live(fresh));
    assert!(!outer.heap().is_live(stale));
    assert_eq!(outer.heap().get_inline(stale, 0), Some(Value::DEAD_POISON));
    assert_eq!(outer.heap().alloc_count(), 4);
}

#[test]
fn weak_map_chain_processes_each_map_once() {
    // The gc_zeal build collects before every allocation, so long chains take minutes there.
    const LENGTH: usize = if cfg!(feature = "gc_zeal") {
        1_000
    } else {
        20_000
    };
    let mut heap = Heap::new();
    let mut maps = Vec::with_capacity(LENGTH);
    let mut keys = Vec::with_capacity(LENGTH + 1);
    {
        let mut scope = RootScope::new(&mut heap);
        let mut previous = alloc_plain(&mut scope);
        keys.push(previous);
        for _ in 0..LENGTH {
            let next = alloc_plain(&mut scope);
            keys.push(next);
            let map = alloc_map(
                &mut scope,
                &[(Value::from_object(previous), Value::from_object(next))],
            );
            maps.push(map);
            previous = next;
        }
    }
    let mut roots: Vec<Value> = maps.iter().map(|&id| Value::from_object(id)).collect();
    roots.push(Value::from_object(keys[0]));
    let mut hooks = NoopHostHooks;
    let stats = collect(&mut heap, &roots, &mut hooks);
    let visits = take_ephemeron_visits();
    assert_eq!(stats.objects_freed, 0);
    assert!(visits <= LENGTH * 3, "visited {visits} entries");
    assert!(heap.is_live(*keys.last().expect("last key")));
    assert!(maps.iter().all(|&map| heap.is_live(map)));
}

#[test]
fn weak_map_cycles_follow_ephemeron_reachability() {
    let mut heap = Heap::new();
    let (first, second, key_a, key_b) = {
        let mut scope = RootScope::new(&mut heap);
        let key_a = alloc_plain(&mut scope);
        let key_b = alloc_plain(&mut scope);
        let first = alloc_map(
            &mut scope,
            &[(Value::from_object(key_a), Value::from_object(key_b))],
        );
        let second = alloc_map(
            &mut scope,
            &[(Value::from_object(key_b), Value::from_object(key_a))],
        );
        (first, second, key_a, key_b)
    };
    let mut hooks = NoopHostHooks;
    let roots = [
        Value::from_object(first),
        Value::from_object(second),
        Value::from_object(key_a),
    ];
    collect(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(key_a) && heap.is_live(key_b));
    assert_eq!(map_entries(&heap, first), 1);
    assert_eq!(map_entries(&heap, second), 1);
    let map_roots = [Value::from_object(first), Value::from_object(second)];
    collect(&mut heap, &map_roots, &mut hooks);
    assert!(!heap.is_live(key_a) && !heap.is_live(key_b));
    assert_eq!(map_entries(&heap, first), 0);
    assert_eq!(map_entries(&heap, second), 0);
}

#[test]
fn weak_map_dead_key_drops_its_value() {
    let mut heap = Heap::new();
    let (map, key, value) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        let map = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        );
        (map, key, value)
    };
    let mut hooks = NoopHostHooks;
    collect(&mut heap, &[Value::from_object(map)], &mut hooks);
    assert!(!heap.is_live(key));
    assert!(!heap.is_live(value));
    assert_eq!(map_entries(&heap, map), 0);
}

#[test]
fn weak_map_value_wakes_keys_in_other_maps() {
    let mut heap = Heap::new();
    let (first, second, key_a, key_b, value) = {
        let mut scope = RootScope::new(&mut heap);
        let key_a = alloc_plain(&mut scope);
        let key_b = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        let first = alloc_map(
            &mut scope,
            &[(Value::from_object(key_a), Value::from_object(key_b))],
        );
        let second = alloc_map(
            &mut scope,
            &[(Value::from_object(key_b), Value::from_object(value))],
        );
        (first, second, key_a, key_b, value)
    };
    let mut hooks = NoopHostHooks;
    let roots = [
        Value::from_object(first),
        Value::from_object(second),
        Value::from_object(key_a),
    ];
    collect(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(key_b));
    assert!(heap.is_live(value));
    let map_roots = [Value::from_object(first), Value::from_object(second)];
    collect(&mut heap, &map_roots, &mut hooks);
    assert!(!heap.is_live(key_a));
    assert!(!heap.is_live(key_b));
    assert!(!heap.is_live(value));
    assert_eq!(map_entries(&heap, first), 0);
    assert_eq!(map_entries(&heap, second), 0);
}

#[test]
fn weak_map_self_references_and_shared_keys() {
    let mut heap = Heap::new();
    let (map, other, dead_key, shared, own_value, first_value, second_value) = {
        let mut scope = RootScope::new(&mut heap);
        let dead_key = alloc_plain(&mut scope);
        let shared = alloc_plain(&mut scope);
        let own_value = alloc_plain(&mut scope);
        let first_value = alloc_plain(&mut scope);
        let second_value = alloc_plain(&mut scope);
        let map = alloc_map(&mut scope, &[]);
        let raw = scope.heap().header(map).payload as u32;
        {
            let entries = &mut scope
                .heap_mut()
                .weak_maps
                .get_raw_mut(raw)
                .expect("weak map")
                .entries;
            entries.insert(Value::from_object(map), Value::from_object(own_value));
            entries.insert(Value::from_object(dead_key), Value::from_object(map));
            entries.insert(Value::from_object(shared), Value::from_object(first_value));
        }
        let other = alloc_map(
            &mut scope,
            &[(Value::from_object(shared), Value::from_object(second_value))],
        );
        (
            map,
            other,
            dead_key,
            shared,
            own_value,
            first_value,
            second_value,
        )
    };
    let mut hooks = NoopHostHooks;
    let roots = [
        Value::from_object(map),
        Value::from_object(other),
        Value::from_object(shared),
    ];
    collect(&mut heap, &roots, &mut hooks);
    assert!(!heap.is_live(dead_key));
    assert!(heap.is_live(own_value));
    assert!(heap.is_live(first_value));
    assert!(heap.is_live(second_value));
    assert_eq!(map_entries(&heap, map), 2);
    assert_eq!(map_entries(&heap, other), 1);
    let map_roots = [Value::from_object(map), Value::from_object(other)];
    collect(&mut heap, &map_roots, &mut hooks);
    assert!(heap.is_live(map) && heap.is_live(other));
    assert!(heap.is_live(own_value));
    assert!(!heap.is_live(shared));
    assert!(!heap.is_live(first_value));
    assert!(!heap.is_live(second_value));
    assert_eq!(map_entries(&heap, map), 1);
    assert_eq!(map_entries(&heap, other), 0);
}

#[test]
fn weak_map_symbol_keys_mark_values() {
    let mut heap = Heap::new();
    let (map, symbol, description, value) = {
        let mut scope = RootScope::new(&mut heap);
        let description = scope.heap_mut().alloc_latin1(b"symbol-key");
        let symbol = scope.heap_mut().alloc_symbol(Some(description), false);
        scope.root_val(Value::from_symbol(symbol));
        let value = alloc_plain(&mut scope);
        let map = alloc_map(
            &mut scope,
            &[(Value::from_symbol(symbol), Value::from_object(value))],
        );
        (map, symbol, description, value)
    };
    let mut hooks = NoopHostHooks;
    let roots = [Value::from_object(map), Value::from_symbol(symbol)];
    collect(&mut heap, &roots, &mut hooks);
    assert!(heap.symbol(symbol).is_some());
    assert!(heap.is_live(value));
    assert_eq!(map_entries(&heap, map), 1);
    collect(&mut heap, &[Value::from_object(map)], &mut hooks);
    assert!(heap.symbol(symbol).is_none());
    assert!(heap.strings.get(description).is_none());
    assert!(!heap.is_live(value));
    assert_eq!(map_entries(&heap, map), 0);
}

#[test]
fn weak_ref_and_finalization_registry_follow_weak_map_values() {
    let mut heap = Heap::new();
    let (map, key, value, weak, registry, held) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        let held = scope.heap_mut().alloc_latin1(b"held");
        scope.root_val(Value::from_string(held));
        let weak_raw = scope.heap_mut().weak_refs.alloc_raw(WeakRefData {
            target: Some(Value::from_object(value)),
        });
        let mut weak_header = ObjHeader::new(ObjectKind::WeakRef);
        weak_header.payload = u64::from(weak_raw);
        let weak = alloc_rooted(&mut scope, SlabClass::Class0, weak_header);
        let registry_raw =
            scope
                .heap_mut()
                .finalization_registries
                .alloc_raw(FinalizationRegistryData {
                    registrations: vec![FinalizationRegistration {
                        target: Value::from_object(value),
                        held: Value::from_string(held),
                        unregister_token: Value::UNDEFINED,
                    }],
                    ..FinalizationRegistryData::default()
                });
        let mut registry_header = ObjHeader::new(ObjectKind::FinalizationRegistry);
        registry_header.payload = u64::from(registry_raw);
        let registry = alloc_rooted(&mut scope, SlabClass::Class0, registry_header);
        let map = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        );
        (map, key, value, weak, registry, held)
    };
    let mut hooks = NoopHostHooks;
    let roots = [
        Value::from_object(map),
        Value::from_object(key),
        Value::from_object(weak),
        Value::from_object(registry),
    ];
    collect(&mut heap, &roots, &mut hooks);
    assert!(heap.is_live(key) && heap.is_live(value));
    assert_eq!(
        heap.weak_refs.get_raw(1).and_then(|data| data.target),
        Some(Value::from_object(value))
    );
    assert!(heap.pending_finalizations.is_empty());
    let roots = [
        Value::from_object(map),
        Value::from_object(weak),
        Value::from_object(registry),
    ];
    collect(&mut heap, &roots, &mut hooks);
    assert!(!heap.is_live(key) && !heap.is_live(value));
    assert_eq!(heap.weak_refs.get_raw(1).and_then(|data| data.target), None);
    assert!(heap.strings.get(held).is_some());
    assert_eq!(
        heap.pending_finalizations,
        vec![Value::from_object(registry)]
    );
    let raw = heap.header(registry).payload as u32;
    let ready = heap
        .finalization_registries
        .get_raw(raw)
        .map(|data| data.ready.len());
    assert_eq!(ready, Some(1));
    assert_eq!(map_entries(&heap, map), 0);
}

#[test]
fn captured_variables_outlive_the_closure_that_captured_them() {
    let source = r#"
        function cells() {
            var n = 1, m = 2;
            (() => n)();
            var box = {};
            var a = () => n, b = () => m;
            return [a(), b()].join(":");
        }
        cells()
    "#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "1:2");
}

#[test]
fn a_pinned_symbol_keeps_its_id() {
    let mut heap = Heap::new();
    let description = heap.alloc_latin1(b"kept");
    let pinned = heap.alloc_symbol(Some(description), false);
    let dropped = heap.alloc_symbol(None, false);
    heap.pin_symbol(pinned);
    heap.pin_symbol(SymbolId(0));
    collect(&mut heap, &[], &mut NoopHostHooks);
    assert_eq!(
        heap.symbol(pinned).and_then(|data| data.description),
        Some(description)
    );
    assert!(heap.strings.get(description).is_some());
    assert!(heap.symbol(dropped).is_none());
    assert_eq!(heap.alloc_symbol(None, false), dropped);
}

/// Nothing but the property holds these symbols. If one is freed, the next symbol gets its id and
/// finds the property of the other.
#[test]
fn a_symbol_lives_as_long_as_the_property_it_names() {
    let holders = [
        "{ [Symbol('a')]: 1 }",
        "Object.defineProperty({}, Symbol('a'), { get: () => 1, enumerable: true })",
        "(() => { const o = { x: 1 }; delete o.x; o[Symbol('a')] = 1; return o })()",
        "Object.assign([1, 2], { [Symbol('a')]: 1 })",
        "Object.assign(function () {}, { [Symbol('a')]: 1 })",
        "class { static [Symbol('a')] = 1 }",
        "Object.freeze({ [Symbol('a')]: 1 })",
        "new Proxy({ [Symbol('a')]: 1 }, {})",
    ];
    for holder in holders {
        let mut engine = crate::Engine::new().expect("engine");
        let mut run = |source: &str| {
            let result = engine.eval_script(source).expect(source);
            engine
                .realm_mut()
                .vm
                .collect_garbage(&mut crate::DefaultHost);
            result
        };
        run(&format!("globalThis.o = {holder}; 0"));
        run("for (let i = 0; i < 9; i++) Symbol('gone'); 0");
        let source = "(() => { const own = Object.getOwnPropertySymbols(o), more = [];
            for (let i = 0; i < 200; i++) more.push(Symbol('other'));
            return [own.length, own[0].description, o[own[0]], more.some((key) => key in o)].join() })()";
        assert_eq!(run(source), "1,a,1,false", "{holder}");
    }
}

// With `gc_zeal`, allocating the object already collects the symbols that it should keep.
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn a_dictionary_lets_go_of_the_symbols_it_no_longer_has() {
    let mut heap = Heap::new();
    let (kept, dropped) = (
        heap.alloc_symbol(None, false),
        heap.alloc_symbol(None, false),
    );
    let mut dict = crate::shape::DictObject::new();
    for symbol in [kept, dropped] {
        dict.insert(
            crate::Atom::from_symbol(symbol),
            crate::PropertyFlags::DEFAULT,
            Value::from_i32(1),
            Value::UNDEFINED,
        );
    }
    dict.remove(crate::Atom::from_symbol(dropped));
    let mut header = plain(ObjectKind::Ordinary);
    header.shape = crate::value::ShapeId::DICT;
    header.aux = heap.dicts.alloc_raw(dict);
    let object = heap.alloc_object(SlabClass::Class0, header);
    collect(&mut heap, &[Value::from_object(object)], &mut NoopHostHooks);
    assert!(heap.symbol(kept).is_some());
    assert!(heap.symbol(dropped).is_none());
    collect(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.symbol(kept).is_none());
}

#[test]
fn shape_symbol_survives_full_collection() {
    let mut heap = Heap::new();
    let (kept, unshaped) = (
        heap.alloc_symbol(None, false),
        heap.alloc_symbol(None, false),
    );
    let shape = heap.shapes.transition(
        crate::value::ShapeId::EMPTY,
        crate::Atom::from_symbol(kept),
        crate::PropertyFlags::DEFAULT,
    );
    assert!(shape.is_dynamic());
    assert!(heap.shapes.names_symbol(kept));
    assert!(!heap.shapes.names_symbol(unshaped));
    let stats = collect(&mut heap, &[], &mut NoopHostHooks);
    assert!(stats.full);
    assert!(heap.symbol(kept).is_some());
    assert!(heap.symbol(unshaped).is_none());
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn loop_of_many_symbol_keys_keeps_shapes_and_symbols_bounded() {
    let mut engine = crate::Engine::new().expect("engine");
    let shapes_before = engine.realm().vm.heap.shapes.len();
    let symbols_before = engine.realm().vm.heap.symbols.live_len();
    engine
        .eval_script(
            "const keys = [];
            for (let k = 0; k < 16; k++) keys.push('k' + k);
            for (let i = 0; i < 100000; i++) {
                const o = {};
                o[keys[i & 15]] = 1;
                o[Symbol()] = i;
            }",
        )
        .expect("eval");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let heap = &engine.realm().vm.heap;
    assert_eq!(heap.shapes.symbol_count(), crate::shape::MAX_SHAPE_SYMBOLS);
    assert!(heap.shapes.len() <= shapes_before + crate::shape::MAX_SHAPE_SYMBOLS + 64);
    assert!(heap.symbols.live_len() <= symbols_before + crate::shape::MAX_SHAPE_SYMBOLS + 64);
}

#[test]
fn plain_objects_and_arrays_mark_prototypes_slots_and_elements() {
    let mut heap = Heap::new();
    let (
        roots,
        obj_proto,
        arr_proto,
        child,
        sparse_child,
        overflow_child,
        text,
        dead_obj,
        dead_array,
    ) = {
        let mut scope = RootScope::new(&mut heap);
        let obj_proto = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let arr_proto = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let child = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let sparse_child = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let overflow_child =
            alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let text = scope.heap_mut().alloc_latin1(b"shared-inline-string");
        scope.root_val(Value::from_string(text));
        let mut ordinary = plain(ObjectKind::Ordinary);
        ordinary.proto = Some(obj_proto);
        let first = alloc_rooted(&mut scope, SlabClass::Class2, ordinary);
        let second = alloc_rooted(&mut scope, SlabClass::Class2, ordinary);
        assert!(
            scope
                .heap_mut()
                .set_inline(first, 0, Value::from_object(child))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(first, 1, Value::from_string(text))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(second, 0, Value::from_object(child))
        );
        assert!(
            scope
                .heap_mut()
                .set_inline(second, 1, Value::from_string(text))
        );
        let mut array_header = plain(ObjectKind::Array);
        array_header.proto = Some(arr_proto);
        let values_array = alloc_rooted(&mut scope, SlabClass::Class0, array_header);
        let values = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedValues(vec![
                Value::from_object(child),
                Value::from_string(text),
            ]));
        let mut header = scope.heap().header(values_array);
        header.elements = Some(values);
        scope.heap_mut().set_header(values_array, &header);
        let numeric_array = alloc_rooted(&mut scope, SlabClass::Class0, array_header);
        let numbers = scope
            .heap_mut()
            .alloc_elements(ElementsKind::PackedI32(vec![1, 2, 3]));
        let mut header = scope.heap().header(numeric_array);
        header.elements = Some(numbers);
        scope.heap_mut().set_header(numeric_array, &header);
        let sparse_array = alloc_rooted(&mut scope, SlabClass::Class0, array_header);
        let mut sparse = SparseElements::with_len(4);
        sparse.insert(2, Value::from_object(sparse_child));
        let sparse_elements = scope
            .heap_mut()
            .alloc_elements(ElementsKind::Sparse(Box::new(sparse)));
        let mut header = scope.heap().header(sparse_array);
        header.elements = Some(sparse_elements);
        scope.heap_mut().set_header(sparse_array, &header);
        let overflow_object =
            alloc_rooted(&mut scope, SlabClass::Class1, plain(ObjectKind::Ordinary));
        assert!(
            scope
                .heap_mut()
                .reserve_outside(overflow_object, 4)
                .is_some()
        );
        assert!(scope.heap_mut().set_outside_value(
            overflow_object,
            3,
            Value::from_object(overflow_child),
        ));

        let dead_obj = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let dead_array = alloc_rooted(&mut scope, SlabClass::Class0, array_header);
        let roots = [
            Value::from_object(first),
            Value::from_object(second),
            Value::from_object(values_array),
            Value::from_object(numeric_array),
            Value::from_object(sparse_array),
            Value::from_object(overflow_object),
        ];
        (
            roots,
            obj_proto,
            arr_proto,
            child,
            sparse_child,
            overflow_child,
            text,
            dead_obj,
            dead_array,
        )
    };
    collect(&mut heap, &roots, &mut NoopHostHooks);
    assert!(heap.is_live(obj_proto));
    assert!(heap.is_live(arr_proto));
    assert!(heap.is_live(child));
    assert!(heap.is_live(sparse_child));
    assert!(heap.is_live(overflow_child));
    for root in roots {
        assert!(heap.is_live(root.as_object().expect("object root")));
    }
    assert!(heap.strings.get(text).is_some());
    assert!(!heap.is_live(dead_obj));
    assert!(!heap.is_live(dead_array));
    assert!(heap.miscounted().is_empty());
}

#[test]
fn deep_rope_and_shared_leaves_are_marked_and_freed() {
    let mut heap = Heap::new();
    let (shared, step, root_rope, other_rope) = {
        let mut scope = RootScope::new(&mut heap);
        let shared = scope.heap_mut().alloc_latin1(b"shared-leaf-text");
        scope.root_val(Value::from_string(shared));
        let step = scope.heap_mut().alloc_latin1(b"step-prefix-text");
        scope.root_val(Value::from_string(step));
        let mut chain = shared;
        for _ in 0..64 {
            chain = scope.heap_mut().strings.rope(chain, step);
        }
        let other = scope.heap_mut().strings.rope(shared, step);
        (shared, step, chain, other)
    };
    let roots = [
        Value::from_string(root_rope),
        Value::from_string(other_rope),
    ];
    collect(&mut heap, &roots, &mut NoopHostHooks);
    assert!(heap.strings.get(shared).is_some());
    assert!(heap.strings.get(step).is_some());
    assert_eq!(
        heap.strings.to_rust_string_lossy(root_rope),
        format!("shared-leaf-text{}", "step-prefix-text".repeat(64))
    );
    assert_eq!(
        heap.strings.to_rust_string_lossy(other_rope),
        "shared-leaf-textstep-prefix-text"
    );
    collect(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.strings.get(shared).is_none());
    assert!(heap.strings.get(root_rope).is_none());
}

#[test]
fn finalization_registry_indexed_unregister_is_o1_for_missing_tokens_and_compacts() {
    let mut heap = Heap::new();
    let (token_a, token_b, missing, targets) = {
        let mut scope = RootScope::new(&mut heap);
        let token_a = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let token_b = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let missing = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let mut targets = Vec::new();
        for _ in 0..200 {
            targets.push(alloc_rooted(
                &mut scope,
                SlabClass::Class0,
                plain(ObjectKind::Ordinary),
            ));
        }
        (token_a, token_b, missing, targets)
    };
    let mut data = FinalizationRegistryData::default();
    for (i, &t) in targets.iter().enumerate() {
        let token = if i < 150 { token_a } else { token_b };
        data.registrations.push(FinalizationRegistration {
            target: Value::from_object(t),
            held: Value::from_i32(i as i32),
            unregister_token: Value::from_object(token),
        });
    }
    assert!(!data.unregister(Value::from_object(missing)));
    assert!(data.unregister(Value::from_object(token_a)));
    assert!(!data.unregister(Value::from_object(token_a)));
    // Compaction removed the 150 tombstones, leaving the 50 token_b registrations intact.
    assert_eq!(data.registrations.len(), 50);
    assert!(data.unregister(Value::from_object(token_b)));
    assert!(data.registrations.iter().all(|r| r.target.is_empty()));
}

#[test]
fn finalization_registry_unregister_preserves_cleanup_semantics() {
    let mut engine = crate::Engine::new().expect("engine");
    let result = engine
        .eval_script(
            "const seen = [];
             const fr = new FinalizationRegistry(v => seen.push(v));
             const keep = {};
             const gone = {};
             const shared = {};
             const absent = {};
             for (let i = 0; i < 128; i++) fr.register({}, i, shared);
             fr.register(keep, 'keep', keep);
             const r1 = fr.unregister(absent);
             const r2 = fr.unregister(shared);
             const r3 = fr.unregister(shared);
             const r4 = fr.unregister(keep);
             [r1, r2, r3, r4].join(',');",
        )
        .expect("eval");
    assert_eq!(result, "false,true,false,true");
}

#[test]
fn weak_map_ephemeron_chain_marks_reachable_values_and_collects_dead_keys() {
    let mut heap = Heap::new();
    let (map, keys, dead_key, dead_val) = {
        let mut scope = RootScope::new(&mut heap);
        let mut keys = Vec::with_capacity(1001);
        for _ in 0..1001 {
            keys.push(alloc_plain(&mut scope));
        }
        let dead_key = alloc_plain(&mut scope);
        let dead_val = alloc_plain(&mut scope);
        let mut entries = Vec::with_capacity(1001);
        for pair in keys.windows(2) {
            entries.push((Value::from_object(pair[0]), Value::from_object(pair[1])));
        }
        entries.push((Value::from_object(dead_key), Value::from_object(dead_val)));
        let map = alloc_map(&mut scope, &entries);
        (map, keys, dead_key, dead_val)
    };
    let roots = [Value::from_object(map), Value::from_object(keys[0])];
    let mut hooks = NoopHostHooks;
    collect(&mut heap, &roots, &mut hooks);
    assert!(keys.iter().all(|&k| heap.is_live(k)));
    assert!(!heap.is_live(dead_key) && !heap.is_live(dead_val));
    let roots_without_head = [Value::from_object(map)];
    collect(&mut heap, &roots_without_head, &mut hooks);
    assert!(keys.iter().all(|&k| !heap.is_live(k)));
    assert_eq!(map_entries(&heap, map), 0);
}
