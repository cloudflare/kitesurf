// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{Arena, ArenaMeta, BufferBytes};

const MAX_SLOTS: usize = 3;
const MAX_FREE: usize = 4;
const DUMMY_BYTES: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dummy(u8);

impl BufferBytes for Dummy {
    const HOLDS_VALUES: bool = true;

    fn buffer_bytes(&self) -> usize {
        usize::from(self.0)
    }
}

#[derive(Clone, Copy)]
struct Model {
    live: [bool; MAX_SLOTS],
    young: [bool; MAX_SLOTS],
    buf_bytes: [usize; MAX_SLOTS],
}

impl Model {
    const fn new() -> Self {
        Self {
            live: [false; MAX_SLOTS],
            young: [false; MAX_SLOTS],
            buf_bytes: [0; MAX_SLOTS],
        }
    }
}

// Track corner transitions so Kani cover properties confirm every proof is non-vacuous.
// Covering these paths ensures bounded traces exercise direct frees and young sweeps.
#[derive(Default)]
struct TraceCoverage {
    freed_bumped_then_young_swept: bool,
    released_while_handed_out_swept: bool,
    reused_freed_slot_after_sweep: bool,
    note_write_revisited: bool,
    freed_bumped_pending: bool,
}

// Fail if any bounded harness ever reaches cold growth paths.
// Bounded Vec capacity keeps Arena behavior exact while pruning cold growth branches.
fn stub_push_slot_cold<T: BufferBytes>(_arena: &mut Arena<T>, _value: T) -> u32 {
    kani::assert(false, "push_slot_cold reached inside bounded arena proof");
    0
}

fn stub_push_free_cold(_meta: &mut ArenaMeta, _raw: u32) {
    kani::assert(false, "push_free_cold reached inside bounded arena proof");
}

fn new_bounded_arena() -> Arena<Dummy> {
    let mut arena = Arena::<Dummy>::new();
    arena.meta.clean.resize(MAX_SLOTS);
    arena
}

// Verify free-list uniqueness and occupancy partition over concrete bounded indices.
// Constant indices up to MAX_FREE avoid symbolic double indirection in CBMC.
fn check_free_list_bounded(arena: &Arena<Dummy>, slots_len: usize) {
    let free_len = arena.meta.free.len();
    assert!(free_len <= MAX_FREE, "free list exceeded bounded capacity");
    for i in 0..MAX_FREE {
        if i >= free_len {
            break;
        }
        let raw = arena.meta.free[i] as usize;
        assert!(raw >= 1 && raw < slots_len, "free entry out of slot bounds");
        if i < arena.meta.unused {
            assert!(
                arena.slots[raw].is_none(),
                "free[0..unused] points to occupied slot"
            );
        } else {
            assert!(
                arena.slots[raw].is_some(),
                "free[unused..] points to empty slot"
            );
        }
    }
    for i in 0..MAX_FREE {
        if i >= free_len {
            break;
        }
        for j in (i + 1)..MAX_FREE {
            if j < free_len {
                assert_ne!(
                    arena.meta.free[i], arena.meta.free[j],
                    "duplicate entry in Arena::free"
                );
            }
        }
    }
}

// Drive candidates(false) with for_each so Chain<Filter, Filter> folds linearly.
// Verifies no empty or duplicate slots are yielded and every live young slot is covered.
fn check_young_candidates(arena: &Arena<Dummy>, model: &Model) {
    let slots_len = arena.slots.len();
    let mut seen_cand = [false; MAX_SLOTS];
    arena.candidates(false).for_each(|raw| {
        let idx = raw as usize;
        assert!(idx >= 1 && idx < slots_len, "young candidate out of bounds");
        assert!(!seen_cand[idx], "duplicate young sweep candidate");
        assert!(
            arena.slots[idx].is_some(),
            "young sweep candidate points to empty slot"
        );
        seen_cand[idx] = true;
    });
    for raw in 1..MAX_SLOTS {
        if raw < slots_len && model.live[raw] && model.young[raw] {
            assert!(
                seen_cand[raw],
                "live young slot omitted from candidates(false)"
            );
        }
    }
}

fn assert_step_invariants(arena: &Arena<Dummy>, model: &Model) {
    let slots_len = arena.slots.len();
    assert!(slots_len >= 1 && slots_len <= MAX_SLOTS);
    assert!(arena.slots[0].is_none(), "reserved slot zero must be None");
    assert!(!model.live[0]);
    assert!(
        arena.meta.unused <= arena.meta.free.len(),
        "unused exceeds free length"
    );
    check_free_list_bounded(arena, slots_len);
    let mut live_count = 0usize;
    let mut model_bytes = 0usize;
    for raw in 1..MAX_SLOTS {
        if raw < slots_len {
            let is_some = arena.slots[raw].is_some();
            assert_eq!(is_some, model.live[raw], "slot occupancy mismatch");
            if is_some {
                live_count += 1;
                model_bytes += model.buf_bytes[raw];
            }
        } else {
            assert!(!model.live[raw], "model live slot past slots_len");
        }
    }
    assert_eq!(
        arena.meta.unused + live_count + 1,
        slots_len,
        "free and live counts fail to partition slots"
    );
    assert_eq!(arena.live_len(), live_count, "live_len accounting mismatch");
    assert_eq!(arena.buffer_bytes(), model_bytes, "buffer bytes mismatch");
    assert_eq!(
        arena.held_bytes(),
        model_bytes + live_count * Arena::<Dummy>::SLOT_BYTES,
        "held bytes mismatch"
    );
}

fn assert_final_invariants(arena: &Arena<Dummy>, model: &Model) {
    assert_step_invariants(arena, model);
    check_young_candidates(arena, model);
}

fn step_alloc(arena: &mut Arena<Dummy>, model: &mut Model, cov: &mut TraceCoverage) {
    let has_free = arena.meta.unused > 0;
    if !has_free && arena.slots.len() >= MAX_SLOTS {
        return;
    }
    let was_swept = arena.meta.swept;
    let raw = arena.alloc_raw(Dummy(DUMMY_BYTES)) as usize;
    assert!(
        raw >= 1 && raw < MAX_SLOTS,
        "alloc_raw returned invalid index"
    );
    assert!(!model.live[raw], "alloc_raw aliased an already live slot");
    if was_swept && has_free {
        cov.reused_freed_slot_after_sweep = true;
    }
    model.live[raw] = true;
    model.young[raw] = true;
    model.buf_bytes[raw] = usize::from(DUMMY_BYTES);
}

fn step_free(arena: &mut Arena<Dummy>, model: &mut Model, cov: &mut TraceCoverage, use_drop: bool) {
    let slots_len = arena.slots.len();
    if slots_len <= 1 {
        return;
    }
    let idx: usize = kani::any();
    kani::assume(idx >= 1 && idx < slots_len);
    let was_live = model.live[idx];
    let bumped = idx >= arena.meta.swept_len;
    let handed_out = arena.meta.free.len() > arena.meta.unused;
    if was_live && arena.meta.swept && handed_out {
        cov.released_while_handed_out_swept = true;
    }
    if was_live && bumped {
        cov.freed_bumped_pending = true;
    }
    if use_drop {
        arena.drop_raw(idx as u32);
    } else {
        let taken = arena.free_raw(idx as u32);
        assert_eq!(taken.is_some(), was_live, "free_raw occupancy mismatch");
    }
    model.live[idx] = false;
    model.young[idx] = false;
    model.buf_bytes[idx] = 0;
}

fn step_note_write(arena: &mut Arena<Dummy>) {
    let slots_len = arena.slots.len();
    if slots_len <= 1 {
        return;
    }
    let idx: usize = kani::any();
    kani::assume(idx >= 1 && idx < slots_len);
    arena.note_write(idx as u32);
}

fn step_young_collection(arena: &mut Arena<Dummy>, model: &mut Model, cov: &mut TraceCoverage) {
    if cov.freed_bumped_pending {
        cov.freed_bumped_then_young_swept = true;
        cov.freed_bumped_pending = false;
    }
    arena.begin_collection(false, |raw, _| {
        cov.note_write_revisited = true;
        model.young[raw as usize] = false;
    });
    let slots_len = arena.slots.len();
    let keep_mask: u8 = kani::any();
    for idx in 1..MAX_SLOTS {
        if idx < slots_len && (keep_mask >> idx) & 1 != 0 && arena.settle(idx as u32).is_some() {
            assert!(model.live[idx], "settle accepted empty slot");
            model.young[idx] = false;
        }
    }
    let mut expected_freed = 0usize;
    for idx in 1..MAX_SLOTS {
        if idx < slots_len && model.live[idx] && model.young[idx] {
            expected_freed += 1;
        }
    }
    let mut callback_freed = 0usize;
    let returned_freed = arena.sweep(false, |_| {
        callback_freed += 1;
    });
    assert_eq!(
        returned_freed, expected_freed,
        "young sweep return mismatch"
    );
    assert_eq!(
        callback_freed, expected_freed,
        "young sweep callback mismatch"
    );
    for idx in 1..MAX_SLOTS {
        if idx < slots_len && model.live[idx] && model.young[idx] {
            model.live[idx] = false;
            model.young[idx] = false;
            model.buf_bytes[idx] = 0;
        }
    }
}

fn step_full_collection_keep_mask(
    arena: &mut Arena<Dummy>,
    model: &mut Model,
    cov: &mut TraceCoverage,
    keep_mask: u8,
) {
    cov.freed_bumped_pending = false;
    arena.begin_collection(true, |_, _| {});
    let slots_len = arena.slots.len();
    let mut marked = [false; MAX_SLOTS];
    for idx in 1..MAX_SLOTS {
        if idx < slots_len && (keep_mask >> idx) & 1 != 0 {
            let settled = arena.settle(idx as u32).is_some();
            assert_eq!(settled, model.live[idx], "full settle occupancy mismatch");
            marked[idx] = settled;
        }
    }
    let mut expected_freed = 0usize;
    for idx in 1..MAX_SLOTS {
        if idx < slots_len && model.live[idx] && !marked[idx] {
            expected_freed += 1;
        }
    }
    let mut callback_freed = 0usize;
    let returned_freed = arena.sweep(true, |_| {
        callback_freed += 1;
    });
    assert_eq!(returned_freed, expected_freed, "full sweep return mismatch");
    assert_eq!(
        callback_freed, expected_freed,
        "full sweep callback mismatch"
    );
    for idx in 1..MAX_SLOTS {
        if idx < slots_len {
            if marked[idx] {
                model.young[idx] = false;
            } else {
                model.live[idx] = false;
                model.young[idx] = false;
                model.buf_bytes[idx] = 0;
            }
        }
    }
}

fn step_fast_alloc(arena: &mut Arena<Dummy>, model: &mut Model) {
    let variant: u8 = kani::any();
    kani::assume(variant < 4);
    let has_free = arena.meta.unused > 0;
    let raw_opt = match variant {
        0 => arena.alloc_free_with(|| Some(Dummy(DUMMY_BYTES))),
        1 => arena.alloc_free_zero_bytes(|| Dummy(0)),
        2 => arena
            .try_alloc_free_with_bytes(Dummy(DUMMY_BYTES), usize::from(DUMMY_BYTES))
            .ok(),
        _ => {
            if !has_free && arena.slots.len() >= MAX_SLOTS {
                return;
            }
            Some(arena.alloc_raw_with_bytes(Dummy(DUMMY_BYTES), usize::from(DUMMY_BYTES)))
        }
    };
    if variant < 3 {
        assert_eq!(raw_opt.is_some(), has_free, "fast free-list alloc mismatch");
    }
    if let Some(raw_u32) = raw_opt {
        let raw = raw_u32 as usize;
        assert!(
            raw >= 1 && raw < MAX_SLOTS,
            "fast alloc returned invalid index"
        );
        assert!(!model.live[raw], "fast alloc aliased an already live slot");
        let buf = if variant == 1 {
            0
        } else {
            usize::from(DUMMY_BYTES)
        };
        model.live[raw] = true;
        model.young[raw] = true;
        model.buf_bytes[raw] = buf;
    }
}

#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(
    super::Arena::push_slot_cold,
    crate::heap::arena::proof::stub_push_slot_cold
)]
#[kani::stub(
    super::ArenaMeta::push_free_cold,
    crate::heap::arena::proof::stub_push_free_cold
)]
fn prove_arena_young_sweep_and_live_len() {
    let mut arena = new_bounded_arena();
    let mut model = Model::new();
    let mut cov = TraceCoverage::default();
    step_alloc(&mut arena, &mut model, &mut cov);
    for _ in 0..2 {
        let alloc_step: bool = kani::any();
        if alloc_step {
            step_alloc(&mut arena, &mut model, &mut cov);
        } else {
            step_free(&mut arena, &mut model, &mut cov, false);
        }
    }
    step_young_collection(&mut arena, &mut model, &mut cov);
    assert_step_invariants(&arena, &model);
    step_alloc(&mut arena, &mut model, &mut cov);
    assert_final_invariants(&arena, &model);
    kani::cover!(
        cov.freed_bumped_then_young_swept,
        "young sweep after freeing a bumped slot"
    );
    kani::cover!(
        cov.reused_freed_slot_after_sweep,
        "alloc reused a slot freed by young sweep"
    );
}

#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(
    super::Arena::push_slot_cold,
    crate::heap::arena::proof::stub_push_slot_cold
)]
#[kani::stub(
    super::ArenaMeta::push_free_cold,
    crate::heap::arena::proof::stub_push_free_cold
)]
fn prove_arena_swept_young_candidates() {
    let mut arena = new_bounded_arena();
    let mut model = Model::new();
    let mut cov = TraceCoverage::default();
    step_alloc(&mut arena, &mut model, &mut cov);
    step_alloc(&mut arena, &mut model, &mut cov);
    step_full_collection_keep_mask(&mut arena, &mut model, &mut cov, 0);
    step_alloc(&mut arena, &mut model, &mut cov);
    for _ in 0..2 {
        let alloc_step: bool = kani::any();
        if alloc_step {
            step_alloc(&mut arena, &mut model, &mut cov);
        } else {
            step_free(&mut arena, &mut model, &mut cov, false);
        }
    }
    step_young_collection(&mut arena, &mut model, &mut cov);
    assert_final_invariants(&arena, &model);
    kani::cover!(
        cov.released_while_handed_out_swept,
        "direct release on swept arena preserved handed-out young tail"
    );
    kani::cover!(
        cov.reused_freed_slot_after_sweep,
        "alloc reused a slot freed on swept arena"
    );
}

#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(
    super::Arena::push_slot_cold,
    crate::heap::arena::proof::stub_push_slot_cold
)]
#[kani::stub(
    super::ArenaMeta::push_free_cold,
    crate::heap::arena::proof::stub_push_free_cold
)]
fn prove_arena_note_write_and_fast_alloc() {
    let mut arena = new_bounded_arena();
    let mut model = Model::new();
    let mut cov = TraceCoverage::default();
    step_alloc(&mut arena, &mut model, &mut cov);
    step_alloc(&mut arena, &mut model, &mut cov);
    // Keep slot 1 old and free slot 2 so both write-barrier and fast-alloc paths are active.
    // Eliminates redundant empty-arena full-sweep branches while testing young revisit paths.
    step_full_collection_keep_mask(&mut arena, &mut model, &mut cov, 1 << 1);
    for _ in 0..2 {
        let op: u8 = kani::any();
        kani::assume(op < 3);
        match op {
            0 => step_fast_alloc(&mut arena, &mut model),
            1 => step_free(&mut arena, &mut model, &mut cov, true),
            _ => step_note_write(&mut arena),
        }
    }
    step_young_collection(&mut arena, &mut model, &mut cov);
    assert_step_invariants(&arena, &model);
    kani::cover!(
        cov.note_write_revisited,
        "written old slot revisited during young collection"
    );
    kani::cover!(
        arena.live_len() >= 1 && arena.meta.unused >= 1,
        "post-collection state holds both live and free slots"
    );
}
