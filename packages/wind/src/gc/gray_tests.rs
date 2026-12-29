// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for ephemerons in the gray graph export.

use alloc::vec;
use alloc::vec::Vec;

use super::{GrayGraphSnapshot, RootScope};
use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass, WeakMapData};
use crate::value::{ObjectId, Value};

fn plain(kind: ObjectKind) -> ObjHeader {
    ObjHeader::new(kind)
}

fn alloc_header(scope: &mut RootScope<'_>, class: SlabClass, header: ObjHeader) -> ObjectId {
    let raw = scope.heap_mut().alloc_object(class, header);
    scope.root_obj(raw)
}

fn alloc_plain(scope: &mut RootScope<'_>) -> ObjectId {
    alloc_header(scope, SlabClass::Class0, plain(ObjectKind::Ordinary))
}

fn alloc_map(scope: &mut RootScope<'_>, entries: &[(Value, Value)]) -> ObjectId {
    let raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData {
        entries: entries.iter().copied().collect(),
        ..WeakMapData::default()
    });
    let mut header = ObjHeader::new(ObjectKind::WeakMap);
    header.payload = u64::from(raw);
    alloc_header(scope, SlabClass::Class0, header)
}

fn pin_node(snapshot: &GrayGraphSnapshot, pin: ObjectId) -> usize {
    snapshot
        .gray_pins
        .iter()
        .find_map(|&(raw, node)| (raw == u64::from(pin.raw())).then_some(node))
        .expect("pin exported")
}

#[test]
fn strong_map_and_pinned_key_export_key_to_value_edge() {
    let mut heap = Heap::new();
    let (map, key, _value) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        let map = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        );
        (map, key, value)
    };
    heap.roots.push(Value::from_object(map));
    let snapshot = heap.export_gray_graph(&[key]);
    assert_eq!(snapshot.gray_pins, vec![(u64::from(key.raw()), 0)]);
    assert_eq!(snapshot.edges, vec![vec![1], vec![]]);
}

#[test]
fn pinned_map_and_strong_key_export_map_to_value_edge() {
    let mut heap = Heap::new();
    let (map, key, _value) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        let map = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        );
        (map, key, value)
    };
    heap.roots.push(Value::from_object(key));
    let snapshot = heap.export_gray_graph(&[map]);
    assert_eq!(snapshot.gray_pins, vec![(u64::from(map.raw()), 0)]);
    assert_eq!(snapshot.edges, vec![vec![1], vec![]]);
}

#[test]
fn pinned_map_and_pinned_key_export_both_edges() {
    let mut heap = Heap::new();
    let (map, key, _value) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        let map = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        );
        (map, key, value)
    };
    let snapshot = heap.export_gray_graph(&[map, key]);
    assert_eq!(
        snapshot.gray_pins,
        vec![(u64::from(map.raw()), 0), (u64::from(key.raw()), 1)]
    );
    assert_eq!(snapshot.edges, vec![vec![2], vec![2], vec![]]);
    assert_eq!(pin_node(&snapshot, key), 1);
}

#[test]
fn ephemeron_chain_across_two_maps_reaches_a_fixpoint() {
    let mut heap = Heap::new();
    let (first, second, key) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let next_key = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        let first = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(next_key))],
        );
        let second = alloc_map(
            &mut scope,
            &[(Value::from_object(next_key), Value::from_object(value))],
        );
        (first, second, key)
    };
    heap.roots.push(Value::from_object(first));
    heap.roots.push(Value::from_object(second));
    let snapshot = heap.export_gray_graph(&[key]);
    assert_eq!(snapshot.gray_pins, vec![(u64::from(key.raw()), 0)]);
    assert_eq!(snapshot.edges, vec![vec![1], vec![2], vec![]]);
}

#[test]
fn value_pointing_back_at_its_key_exports_the_back_edge() {
    let mut heap = Heap::new();
    let (map, key, _value) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let value = alloc_header(&mut scope, SlabClass::Class2, plain(ObjectKind::Ordinary));
        assert!(
            scope
                .heap_mut()
                .set_inline(value, 0, Value::from_object(key))
        );
        let map = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        );
        (map, key, value)
    };
    heap.roots.push(Value::from_object(map));
    let snapshot = heap.export_gray_graph(&[key]);
    assert_eq!(snapshot.gray_pins, vec![(u64::from(key.raw()), 0)]);
    assert_eq!(snapshot.edges, vec![vec![1], vec![0]]);
}

#[test]
fn unpinned_dead_key_gives_no_ephemeron_edge() {
    let mut heap = Heap::new();
    let map = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(value))],
        )
    };
    let snapshot = heap.export_gray_graph(&[map]);
    assert_eq!(snapshot.gray_pins, vec![(u64::from(map.raw()), 0)]);
    assert_eq!(snapshot.edges, vec![Vec::<usize>::new()]);
}

#[test]
fn symbol_keys_use_the_safe_side() {
    let mut heap = Heap::new();
    let (strong_map, strong_value, gray_map, gray_symbol, _gray_value) = {
        let mut scope = RootScope::new(&mut heap);
        let strong_symbol = scope.heap_mut().alloc_symbol(None, false);
        scope.root_val(Value::from_symbol(strong_symbol));
        let strong_value = alloc_plain(&mut scope);
        let strong_map = alloc_map(
            &mut scope,
            &[(
                Value::from_symbol(strong_symbol),
                Value::from_object(strong_value),
            )],
        );
        let gray_symbol = scope.heap_mut().alloc_symbol(None, false);
        scope.root_val(Value::from_symbol(gray_symbol));
        let gray_value = alloc_plain(&mut scope);
        let gray_map = alloc_map(
            &mut scope,
            &[(
                Value::from_symbol(gray_symbol),
                Value::from_object(gray_value),
            )],
        );
        (strong_map, strong_value, gray_map, gray_symbol, gray_value)
    };
    heap.roots.push(Value::from_object(strong_map));
    heap.roots.push(Value::from_symbol(gray_symbol));
    let strong = heap.export_gray_graph(&[strong_value]);
    assert!(strong.gray_pins.is_empty());
    assert!(strong.edges.is_empty());
    let snapshot = heap.export_gray_graph(&[gray_map]);
    assert_eq!(snapshot.gray_pins, vec![(u64::from(gray_map.raw()), 0)]);
    assert_eq!(snapshot.edges, vec![vec![1], vec![]]);
}

#[test]
fn strong_map_chain_marks_values_strong_to_a_fixpoint() {
    let mut heap = Heap::new();
    let (first, second, key, value) = {
        let mut scope = RootScope::new(&mut heap);
        let key = alloc_plain(&mut scope);
        let next_key = alloc_plain(&mut scope);
        let value = alloc_plain(&mut scope);
        let first = alloc_map(
            &mut scope,
            &[(Value::from_object(key), Value::from_object(next_key))],
        );
        let second = alloc_map(
            &mut scope,
            &[(Value::from_object(next_key), Value::from_object(value))],
        );
        (first, second, key, value)
    };
    heap.roots.push(Value::from_object(first));
    heap.roots.push(Value::from_object(second));
    heap.roots.push(Value::from_object(key));
    let snapshot = heap.export_gray_graph(&[value]);
    assert!(snapshot.gray_pins.is_empty());
    assert!(snapshot.edges.is_empty());
}

#[test]
fn strong_map_and_strong_key_make_value_strong_and_outside_graph() {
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
    heap.roots.push(Value::from_object(map));
    heap.roots.push(Value::from_object(key));
    let snapshot = heap.export_gray_graph(&[value]);
    assert!(snapshot.gray_pins.is_empty());
    assert!(snapshot.edges.is_empty());
}
