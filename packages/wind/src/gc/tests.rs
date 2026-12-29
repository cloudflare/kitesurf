// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for rooting, mark-sweep, ephemerons, weak refs, and gray graphs.

use crate::heap::{
};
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
    let closure_index = heap.closures.alloc_raw(ClosureData {
        env: None,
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
    let mut heap = Heap::new();
        let mut scope = RootScope::new(&mut heap);
        let target = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let held = scope.heap_mut().alloc_latin1(b"held");
        scope.root_val(Value::from_string(held));
        let raw = scope
            .heap_mut()
            .finalization_registries
            .alloc_raw(FinalizationRegistryData {
                registrations: vec![FinalizationRegistration {
                    target: Value::from_object(target),
                    held: Value::from_string(held),
                }],
            });
        let mut header = ObjHeader::new(ObjectKind::FinalizationRegistry);
        header.payload = u64::from(raw);
        let registry = alloc_rooted(&mut scope, SlabClass::Class0, header);
    };
    let mut hooks = NoopHostHooks;
    assert!(!heap.is_live(target));
    assert_eq!(
    );
    assert_eq!(stats.strings_freed, 0);
    assert!(heap.strings.get(held).is_some());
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
        let mut scope = RootScope::new(&mut heap);
        let reaction = alloc_rooted(&mut scope, SlabClass::Class0, plain(ObjectKind::Ordinary));
        let result = scope.heap_mut().alloc_latin1(b"promise-result");
        scope.root_val(Value::from_string(result));
        });
    };
    let mut hooks = NoopHostHooks;
    assert!(heap.strings.get(result).is_some());
    assert!(heap.is_live(reaction));
    let stats = collect(&mut heap, &[], &mut hooks);
    assert!(stats.strings_freed >= 1);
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
}

#[cfg(feature = "gc_zeal")]
#[test]
fn unrooted_handle_is_poisoned_by_gc_zeal_allocation() {
    let mut heap = Heap::new();
    let stale = {
        assert!(scope.heap_mut().set_inline(id, 0, Value::from_i32(9)));
        id
    };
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
        run("for (let i = 0; i < 9; i++) Symbol('gone'); 0");
// With `gc_zeal`, allocating the object already collects the symbols that it should keep.
#[cfg(not(feature = "gc_zeal"))]
    collect(&mut heap, &[], &mut NoopHostHooks);
    assert!(heap.symbol(kept).is_none());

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
