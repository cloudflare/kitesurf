// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::collections::{BTreeMap, BTreeSet};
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

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "live slot")]
fn pop_free_debug_asserts_on_live_slot() {
    let mut arena: Arena<Vec<Value>> = Arena::new();
    let live = arena.alloc_raw(Vec::new());
    arena.meta.free.push(live);
    arena.meta.unused = arena.meta.free.len();
    let _ = arena.pop_free();
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ModelEntry {
    id: u64,
    extra: Vec<u8>,
}

impl ModelEntry {
    fn new(id: u64, len: usize) -> Self {
        let mut extra = Vec::new();
        extra.reserve_exact(len);
        extra.resize(len, id as u8);
        Self { id, extra }
    }

    fn resize_exact(&mut self, len: usize) {
        let mut next = Vec::new();
        next.reserve_exact(len);
        next.resize(len, self.id as u8);
        self.extra = next;
    }
}

impl BufferBytes for ModelEntry {
    fn entries(&self) -> usize {
        self.extra.len()
    }

    fn buffer_bytes(&self) -> usize {
        self.extra.capacity()
    }
}

struct SeededRng(u64);

impl SeededRng {
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as u32
    }

    fn range(&mut self, bound: usize) -> usize {
        (self.next_u32() as usize) % bound
    }
}

struct ArenaModel {
    arena: Arena<ModelEntry>,
    live: BTreeMap<u32, (u64, usize)>,
    survived: BTreeSet<u32>,
    clean: BTreeSet<u32>,
    written: BTreeSet<u32>,
    next_id: u64,
}

impl ArenaModel {
    fn new() -> Self {
        Self {
            arena: Arena::new(),
            live: BTreeMap::new(),
            survived: BTreeSet::new(),
            clean: BTreeSet::new(),
            written: BTreeSet::new(),
            next_id: 1,
        }
    }

    fn verify_all(&self) {
        self.arena.check_free_list_invariants("model");
        assert_eq!(self.arena.live_len(), self.live.len());
        assert!(self.arena.accounting_exact());
        let expected_bytes: usize = self.live.values().map(|&(_, bytes)| bytes).sum();
        assert_eq!(self.arena.buffer_bytes(), expected_bytes);
        let actual: BTreeMap<u32, (u64, usize)> = self
            .arena
            .iter_live()
            .map(|(raw, entry)| (raw, (entry.id, entry.buffer_bytes())))
            .collect();
        assert_eq!(actual, self.live);
    }

    fn verify_young_candidates(&self) {
        let mut cands: Vec<u32> = self.arena.candidates(false).collect();
        let before = cands.len();
        cands.sort_unstable();
        cands.dedup();
        assert_eq!(cands.len(), before, "candidates(false) duplicated a slot");
        let expected: Vec<u32> = self
            .live
            .keys()
            .copied()
            .filter(|raw| !self.survived.contains(raw))
            .collect();
        assert_eq!(cands, expected, "candidates(false) missed or added slots");
    }

    fn pick_live(&self, rng: &mut SeededRng) -> Option<u32> {
        if self.live.is_empty() {
            return None;
        }
        let target = rng.range(self.live.len());
        self.live.keys().nth(target).copied()
    }

    fn step_alloc(&mut self, rng: &mut SeededRng) {
        let id = self.next_id;
        self.next_id += 1;
        let len = rng.range(48);
        let entry = ModelEntry::new(id, len);
        let bytes = entry.buffer_bytes();
        let raw = if rng.range(4) == 0 {
            self.arena
                .alloc_free_with(|| Some(entry.clone()))
                .unwrap_or_else(|| self.arena.alloc_raw(entry))
        } else {
            self.arena.alloc_raw(entry)
        };
        assert!(
            !self.live.contains_key(&raw),
            "alloc aliased live slot {raw}"
        );
        self.live.insert(raw, (id, bytes));
        self.survived.remove(&raw);
        self.clean.remove(&raw);
    }

    fn step_free(&mut self, rng: &mut SeededRng, drop_in_place: bool) {
        let Some(raw) = self.pick_live(rng) else {
            assert!(self.arena.free_raw(1).is_none());
            return;
        };
        let expected = self.live.remove(&raw).expect("live slot");
        self.survived.remove(&raw);
        self.clean.remove(&raw);
        if drop_in_place {
            self.arena.drop_raw(raw);
            assert!(self.arena.get_raw(raw).is_none());
        } else {
            let removed = self.arena.free_raw(raw).expect("freed live slot");
            assert_eq!((removed.id, removed.buffer_bytes()), expected);
            assert!(self.arena.free_raw(raw).is_none());
        }
    }

    fn step_mutate(&mut self, rng: &mut SeededRng, use_revise: bool) {
        let Some(raw) = self.pick_live(rng) else {
            return;
        };
        let new_len = rng.range(64);
        let new_id = self.next_id;
        self.next_id += 1;
        let bytes = if use_revise {
            self.arena
                .revise(raw, |entry| {
                    entry.id = new_id;
                    entry.resize_exact(new_len);
                    entry.buffer_bytes()
                })
                .expect("live slot")
        } else {
            if self.clean.remove(&raw) {
                self.written.insert(raw);
            }
            let mut guard = self.arena.get_raw_mut(raw).expect("live slot");
            guard.id = new_id;
            guard.resize_exact(new_len);
            guard.buffer_bytes()
        };
        self.live.insert(raw, (new_id, bytes));
    }

    fn step_young_sweep(&mut self, rng: &mut SeededRng) {
        self.verify_young_candidates();
        let prev_written = core::mem::take(&mut self.written);
        let mut revisited = BTreeSet::new();
        self.arena.begin_collection(false, |raw, entry| {
            let &(expected_id, _) = self.live.get(&raw).expect("revisited live slot");
            assert_eq!(entry.id, expected_id);
            assert!(prev_written.contains(&raw));
            assert!(revisited.insert(raw));
        });
        let expected_revisit: BTreeSet<u32> = prev_written
            .into_iter()
            .filter(|raw| self.live.contains_key(raw) && !self.clean.contains(raw))
            .collect();
        assert_eq!(revisited, expected_revisit);
        self.clean.extend(revisited);

        let keys: Vec<u32> = self.live.keys().copied().collect();
        for raw in keys {
            if rng.range(2) == 0 {
                continue;
            }
            let expected_some = !self.clean.contains(&raw);
            let settled = self.arena.settle(raw).map(|entry| entry.id);
            if expected_some {
                assert_eq!(settled, Some(self.live[&raw].0));
                self.clean.insert(raw);
                assert!(self.arena.settle(raw).is_none());
            } else {
                assert!(settled.is_none());
            }
        }

        let mut expected_freed = Vec::new();
        let mut dead_keys = Vec::new();
        for (&raw, &(id, _)) in &self.live {
            if !self.clean.contains(&raw) {
                expected_freed.push(id);
                dead_keys.push(raw);
            }
        }
        expected_freed.sort_unstable();
        let mut actual_freed = Vec::new();
        let count = self.arena.sweep(false, |entry| actual_freed.push(entry.id));
        actual_freed.sort_unstable();
        assert_eq!(count, expected_freed.len());
        assert_eq!(actual_freed, expected_freed);
        for raw in dead_keys {
            self.live.remove(&raw);
        }
        self.survived = self.live.keys().copied().collect();
        self.clean = self.survived.clone();
    }

    fn step_full_sweep(&mut self, rng: &mut SeededRng) {
        self.written.clear();
        self.clean.clear();
        self.arena
            .begin_collection(true, |_, _| panic!("full collection must not revisit"));
        let keys: Vec<u32> = self.live.keys().copied().collect();
        for raw in keys {
            if rng.range(3) == 0 {
                continue;
            }
            let settled = self.arena.settle(raw).map(|entry| entry.id);
            assert_eq!(settled, Some(self.live[&raw].0));
            self.clean.insert(raw);
            assert!(self.arena.settle(raw).is_none());
        }
        let mut expected_freed = Vec::new();
        let mut dead_keys = Vec::new();
        for (&raw, &(id, _)) in &self.live {
            if !self.clean.contains(&raw) {
                expected_freed.push(id);
                dead_keys.push(raw);
            }
        }
        expected_freed.sort_unstable();
        let mut actual_freed = Vec::new();
        let count = self.arena.sweep(true, |entry| actual_freed.push(entry.id));
        actual_freed.sort_unstable();
        assert_eq!(count, expected_freed.len());
        assert_eq!(actual_freed, expected_freed);
        for raw in dead_keys {
            self.live.remove(&raw);
        }
        self.survived = self.live.keys().copied().collect();
        self.clean = self.survived.clone();
        if rng.range(2) == 0 {
            self.arena.trim(rng.range(2) == 0);
        }
    }
}

#[test]
fn seeded_arena_operations_match_btree_model() {
    let mut rng = SeededRng(0xA1E4_5EED_CAFE_BABEu64);
    let mut model = ArenaModel::new();
    for _ in 0..4_000 {
        let live = model.live.len();
        let op = rng.range(100);
        if op < 38 && live < 128 {
            model.step_alloc(&mut rng);
        } else if op < 58 {
            let drop_in_place = rng.range(2) == 0;
            model.step_free(&mut rng, drop_in_place);
        } else if op < 76 {
            let use_revise = rng.range(3) == 0;
            model.step_mutate(&mut rng, use_revise);
        } else if op < 92 {
            model.step_young_sweep(&mut rng);
        } else {
            model.step_full_sweep(&mut rng);
        }
        model.verify_all();
    }
    model.step_full_sweep(&mut rng);
    model.verify_all();
    for _ in 0..2_200 {
        model.step_alloc(&mut rng);
    }
    for _ in 0..2_150 {
        let drop_in_place = rng.range(2) == 0;
        model.step_free(&mut rng, drop_in_place);
    }
    model.step_full_sweep(&mut rng);
    model.arena.trim(true);
    model.verify_all();
    for _ in 0..500 {
        let op = rng.range(100);
        if op < 40 && model.live.len() < 128 {
            model.step_alloc(&mut rng);
        } else if op < 60 {
            let drop_in_place = rng.range(2) == 0;
            model.step_free(&mut rng, drop_in_place);
        } else if op < 80 {
            let use_revise = rng.range(3) == 0;
            model.step_mutate(&mut rng, use_revise);
        } else if op < 94 {
            model.step_young_sweep(&mut rng);
        } else {
            model.step_full_sweep(&mut rng);
        }
        model.verify_all();
    }
}
