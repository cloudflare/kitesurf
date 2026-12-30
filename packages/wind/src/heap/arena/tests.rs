// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec;
use alloc::vec::Vec;
use super::*;
use crate::value::Value;

fn full_sweep_keeping(arena: &mut Arena<Vec<Value>>, keep: &[u32]) {
    arena.begin_collection(true, |_, _| {});
    for &raw in keep {
        assert!(arena.settle(raw).is_some());
    }
    arena.sweep(true, drop);
}

#[test]
fn release_slot_preserves_handed_out_young_candidates_for_sweep() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let slots: Vec<u32> = (0..6).map(|_| arena.alloc_raw(Vec::new())).collect();
    let kept = [slots[0], slots[2], slots[4]];
    full_sweep_keeping(&mut arena, &kept);
    let young: Vec<u32> = (0..2).map(|_| arena.alloc_raw(Vec::new())).collect();
    let old = slots[0];
    arena.free_raw(old);
    let mut candidates: Vec<u32> = arena.candidates(false).collect();
    candidates.sort_unstable();
    let mut expected = young.clone();
    expected.sort_unstable();
    assert_eq!(candidates, expected);
    arena.begin_collection(false, |_, _| {});
    assert!(arena.settle(young[0]).is_some());
    assert_eq!(arena.sweep(false, drop), 1);
    assert!(arena.get_raw(young[0]).is_some());
    assert!(arena.get_raw(young[1]).is_none());
    assert!(arena.get_raw(old).is_none());
    assert_eq!(arena.live_len(), 3);
    assert!(arena.accounting_exact());
}

#[test]
fn release_slot_removes_freed_young_slot_without_duplicating_free_list() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let slots: Vec<u32> = (0..5).map(|_| arena.alloc_raw(Vec::new())).collect();
    full_sweep_keeping(&mut arena, &[slots[0]]);
    let y1 = arena.alloc_raw(Vec::new());
    let y2 = arena.alloc_raw(Vec::new());
    let y3 = arena.alloc_raw(Vec::new());
    arena.free_raw(y2);
    let candidates: Vec<u32> = arena.candidates(false).collect();
    assert_eq!(candidates, vec![y1, y3]);
    let y4 = arena.alloc_raw(Vec::new());
    assert_eq!(y4, y2);
    arena.begin_collection(false, |_, _| {});
    assert_eq!(arena.sweep(false, drop), 3);
    assert_eq!(arena.live_len(), 1);
    assert!(arena.accounting_exact());
    let mut fresh: Vec<u32> = (0..4).map(|_| arena.alloc_raw(Vec::new())).collect();
    fresh.sort_unstable();
    fresh.dedup();
    assert_eq!(fresh.len(), 4);
    assert_eq!(arena.live_len(), 5);
}

#[test]
fn free_raw_on_bumped_young_slot_does_not_duplicate_in_young_sweep() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let old = arena.alloc_raw(Vec::new());
    full_sweep_keeping(&mut arena, &[old]);
    assert_eq!(arena.meta.swept_len, 2);
    let bumped_dead = arena.alloc_raw(Vec::new());
    let bumped_reused = arena.alloc_raw(Vec::new());
    let bumped_kept = arena.alloc_raw(Vec::new());
    arena.free_raw(bumped_dead);
    arena.free_raw(bumped_reused);
    let reallocated = arena.alloc_raw(Vec::new());
    assert_eq!(reallocated, bumped_reused);
    let candidates: Vec<u32> = arena.candidates(false).collect();
    assert_eq!(candidates, vec![reallocated, bumped_kept]);
    arena.begin_collection(false, |_, _| {});
    assert!(arena.settle(bumped_kept).is_some());
    assert_eq!(arena.sweep(false, drop), 1);
    assert_eq!(arena.live_len(), 2);
    assert!(arena.accounting_exact());
    let next = [arena.alloc_raw(Vec::new()), arena.alloc_raw(Vec::new())];
    assert_ne!(next[0], next[1]);
    assert_eq!(arena.live_len(), 4);
}

#[test]
fn unswept_owned_arena_bounds_free_list_on_release_slot() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let mut slots: Vec<u32> = (0..16)
        .map(|_| arena.alloc_raw(vec![Value::TRUE]))
        .collect();
    for _ in 0..8 {
        for &raw in &slots {
            arena.free_raw(raw);
        }
        assert_eq!(arena.live_len(), 0);
        slots = (0..16)
            .map(|_| arena.alloc_raw(vec![Value::TRUE]))
            .collect();
        assert_eq!(arena.live_len(), 16);
        assert!(arena.meta.free.len() <= 16);
        assert!(arena.accounting_exact());
    }
}
