// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec::Vec;
use core::num::NonZeroU32;

use crate::value::{ChunkId, ObjectId, TAG_OBJECT, Value};
use crate::vm::frame::{
    CallFrame, FRAME_FEEDS_LOOP, FRAME_HAS_COLD, FRAME_IS_GENERATOR, FRAME_IS_INVOKE,
};
use crate::vm::{ParkedSlot, Vm, visit_data_roots};

const CLOSURE_ID_BASE: u32 = 0x1000;
const PARKED_CLOSURE_ID: u32 = 0x2000;

const fn tagged_regs_array<const CAP: usize>() -> [Value; CAP] {
    let mut arr = [Value::UNDEFINED; CAP];
    let mut idx = 0;
    while idx < CAP {
        let raw = NonZeroU32::new((idx as u32) + 1).expect("nonzero slot id");
        arr[idx] = Value::from_object(ObjectId::new(raw));
        idx += 1;
    }
    arr
}

const TAGGED_6: [Value; 6] = tagged_regs_array::<6>();
const TAGGED_8: [Value; 8] = tagged_regs_array::<8>();

fn make_frame(reg_base: u32, reg_end: u32, flags: u16, closure_raw: u32) -> CallFrame {
    let chunk = ChunkId::new(NonZeroU32::MIN);
    let closure = ObjectId::from_raw(closure_raw).expect("nonzero closure id");
    CallFrame::new(
        chunk,
        closure,
        0,
        reg_base,
        0,
        0,
        flags,
        u16::MAX,
        reg_end,
        0,
        0,
        0,
    )
}

fn frame_start(frame: &CallFrame) -> usize {
    let gen_slot = usize::from(frame.has_flag(FRAME_IS_GENERATOR));
    (frame.reg_base() as usize).saturating_sub(gen_slot)
}

fn slot_owned_by_any_frame(frames: &[CallFrame], slot: usize) -> bool {
    let mut owned = false;
    for frame in frames {
        let start = frame_start(frame);
        let end = frame.reg_end() as usize;
        if slot >= start && slot < end {
            owned = true;
        }
    }
    owned
}

fn expected_max_end(frames: &[CallFrame]) -> usize {
    let mut max_end = 0;
    for frame in frames {
        max_end = max_end.max(frame.reg_end() as usize);
    }
    max_end
}

fn build_arbitrary_regs<const CAP: usize>(initial_len: usize) -> ([Value; CAP], Vec<Value>) {
    let mut snapshot = [Value::UNDEFINED; CAP];
    let mut idx = 0;
    while idx < CAP {
        snapshot[idx] = Value::from_bits(kani::any());
        idx += 1;
    }
    let mut regs = Vec::from(snapshot);
    regs.truncate(initial_len);
    (snapshot, regs)
}

// Build a fixed-length symbolic frame stack with monotonically non-decreasing start indices.
// Constant N keeps CBMC from unrolling frame loops up to the register-fill unwind bound.
fn build_symbolic_frames<const N: usize>(max_bound: u32) -> Vec<CallFrame> {
    let mut arr = [make_frame(0, 0, 0, CLOSURE_ID_BASE); N];
    let mut prev_start = 0usize;
    let mut idx = 0;
    while idx < N {
        let reg_base: u32 = kani::any();
        let reg_end: u32 = kani::any();
        let flags: u16 = kani::any();
        kani::assume(reg_base <= max_bound);
        kani::assume(reg_end >= reg_base && reg_end <= max_bound);
        let frame = make_frame(reg_base, reg_end, flags, CLOSURE_ID_BASE + idx as u32);
        let start = frame_start(&frame);
        if idx > 0 {
            kani::assume(prev_start <= start);
        }
        prev_start = start;
        arr[idx] = frame;
        idx += 1;
    }
    Vec::from(arr)
}

fn symbolic_parked_slot(max_bound: u32) -> ParkedSlot {
    let has_parked: bool = kani::any();
    if !has_parked {
        return ParkedSlot::default();
    }
    let base: u32 = kani::any();
    let end: u32 = kani::any();
    kani::assume(base > 0 && base <= max_bound);
    kani::assume(end >= base && end <= max_bound);
    let frame = make_frame(
        base,
        end,
        FRAME_IS_GENERATOR | FRAME_FEEDS_LOOP,
        PARKED_CLOSURE_ID,
    );
    ParkedSlot::with_frame(frame)
}

// Check the full register-gap and visit_data_roots contract for any symbolic probe index.
// Universal quantification over probe < regs.len() proves every slot without O(CAP) arrays.
fn assert_drop_and_visit_contract<const N: usize, const CAP: usize>(
    vm: &mut Vm,
    snapshot: &[Value; CAP],
    initial_len: usize,
) {
    let expected_len = initial_len.min(expected_max_end(&vm.frames));

    vm.drop_unused_registers();

    assert!(vm.spilled_parked);
    assert!(vm.parked_gen.parked_frame().is_none());
    assert_eq!(vm.regs.len(), expected_len);
    assert_eq!(vm.regs_limit, vm.regs.len());

    let probe: usize = kani::any();
    if !vm.regs.is_empty() {
        kani::assume(probe < vm.regs.len());
    }
    let probe_id = (probe as u32).wrapping_add(1);
    let mut probe_visited = false;
    let mut visited_closure = [false; N];

    visit_data_roots(vm, &mut |value| {
        let bits = value.to_bits();
        assert_eq!(bits >> 48, TAG_OBJECT >> 48);
        let raw = bits as u32;
        if raw >= CLOSURE_ID_BASE {
            let fi = (raw - CLOSURE_ID_BASE) as usize;
            assert!(fi < N);
            visited_closure[fi] = true;
        } else {
            assert!(raw >= 1 && (raw as usize) <= vm.regs.len());
            if raw == probe_id {
                probe_visited = true;
            }
        }
    });

    let mut f = 0;
    while f < N {
        assert!(visited_closure[f]);
        f += 1;
    }

    if !vm.regs.is_empty() {
        let owned = slot_owned_by_any_frame(&vm.frames, probe);
        assert_eq!(probe_visited, owned);
        if probe_visited {
            assert_eq!(vm.regs[probe], snapshot[probe]);
        } else {
            assert_eq!(vm.regs[probe], Value::UNDEFINED);
        }
    }
}

fn check_ownership_n<const N: usize>() -> (bool, bool, bool, bool) {
    const CAP: usize = 6;
    let initial_len: usize = kani::any();
    kani::assume(initial_len <= CAP);

    let mut regs = Vec::from(TAGGED_6);
    regs.truncate(initial_len);
    let frames = build_symbolic_frames::<N>(CAP as u32);
    let parked = symbolic_parked_slot(CAP as u32);
    let mut vm = Vm::new(regs, frames, parked);

    assert_drop_and_visit_contract::<N, CAP>(&mut vm, &TAGGED_6, initial_len);

    let mut has_gap = false;
    let mut has_gen_owner = false;
    let mut has_nested_smaller_end = false;
    let mut idx = 0;
    while idx < N {
        let frame = vm.frames[idx];
        let base = frame.reg_base() as usize;
        if frame.has_flag(FRAME_IS_GENERATOR) && base > 0 && base - 1 < vm.regs.len() {
            has_gen_owner = true;
        }
        if idx == 0 && frame_start(&frame) > 0 && !vm.regs.is_empty() {
            has_gap = true;
        }
        if idx > 0 {
            let prev_end = vm.frames[idx - 1].reg_end() as usize;
            let start = frame_start(&frame);
            if prev_end < start && prev_end < vm.regs.len() {
                has_gap = true;
            }
            if (frame.reg_end() as usize) < prev_end {
                has_nested_smaller_end = true;
            }
        }
        idx += 1;
    }

    (
        has_gap,
        has_gen_owner,
        has_nested_smaller_end,
        initial_len > vm.regs.len(),
    )
}

#[kani::proof]
#[kani::unwind(8)]
fn prove_ownership_n1() {
    let (has_gap, has_gen_owner, _, truncated) = check_ownership_n::<1>();
    kani::cover!(has_gap);
    kani::cover!(has_gen_owner);
    kani::cover!(truncated);
}

#[kani::proof]
#[kani::unwind(8)]
fn prove_ownership_n2() {
    let (has_gap, has_gen_owner, has_nested_smaller_end, truncated) = check_ownership_n::<2>();
    kani::cover!(has_gap);
    kani::cover!(has_gen_owner);
    kani::cover!(has_nested_smaller_end);
    kani::cover!(truncated);
}

// Run the exact same two-frame ownership assertions without cover playback traces.
// Keeps expected-fail mutant targets fast while exercising the identical contract check.
#[kani::proof]
#[kani::unwind(8)]
fn prove_mutant_n2() {
    let _ = check_ownership_n::<2>();
}

#[kani::proof]
#[kani::unwind(8)]
fn prove_ownership_n3() {
    let (has_gap, has_gen_owner, has_nested_smaller_end, truncated) = check_ownership_n::<3>();
    kani::cover!(has_gap);
    kani::cover!(has_gen_owner);
    kani::cover!(has_nested_smaller_end);
    kani::cover!(truncated);
}

#[kani::proof]
#[kani::unwind(8)]
fn prove_ownership_n4() {
    let (has_gap, has_gen_owner, has_nested_smaller_end, truncated) = check_ownership_n::<4>();
    kani::cover!(has_gap);
    kani::cover!(has_gen_owner);
    kani::cover!(has_nested_smaller_end);
    kani::cover!(truncated);
}

#[kani::proof]
#[kani::unwind(8)]
fn prove_drop_unused_arbitrary_values() {
    const N: usize = 4;
    const CAP: usize = 6;
    let initial_len: usize = kani::any();
    kani::assume(initial_len <= CAP);

    let (snapshot, regs) = build_arbitrary_regs::<CAP>(initial_len);
    let frames = build_symbolic_frames::<N>(CAP as u32);
    let parked = symbolic_parked_slot(CAP as u32);
    let mut vm = Vm::new(regs, frames, parked);

    let expected_len = initial_len.min(expected_max_end(&vm.frames));
    vm.drop_unused_registers();

    assert!(vm.spilled_parked);
    assert!(vm.parked_gen.parked_frame().is_none());
    assert_eq!(vm.regs.len(), expected_len);
    assert_eq!(vm.regs_limit, vm.regs.len());

    let mut cleared_gap = false;
    let mut preserved_gen_owner = false;
    if !vm.regs.is_empty() {
        let probe: usize = kani::any();
        kani::assume(probe < vm.regs.len());
        let owned = slot_owned_by_any_frame(&vm.frames, probe);
        if owned {
            assert_eq!(vm.regs[probe], snapshot[probe]);
        } else {
            assert_eq!(vm.regs[probe], Value::UNDEFINED);
            if snapshot[probe] != Value::UNDEFINED {
                cleared_gap = true;
            }
        }
        let mut idx = 0;
        while idx < N {
            let frame = vm.frames[idx];
            let base = frame.reg_base() as usize;
            if frame.has_flag(FRAME_IS_GENERATOR)
                && base > 0
                && probe == base - 1
                && snapshot[probe] != Value::UNDEFINED
            {
                preserved_gen_owner = true;
            }
            idx += 1;
        }
    }

    kani::cover!(cleared_gap);
    kani::cover!(preserved_gen_owner);
    kani::cover!(initial_len > vm.regs.len());
}

#[kani::proof]
#[kani::unwind(10)]
fn prove_empty_frames_truncates_all() {
    const CAP: usize = 8;
    let initial_len: usize = kani::any();
    kani::assume(initial_len <= CAP);

    let (_, regs) = build_arbitrary_regs::<CAP>(initial_len);
    let had_parked: bool = kani::any();
    let parked = if had_parked {
        let frame = make_frame(
            2,
            5,
            FRAME_IS_GENERATOR | FRAME_FEEDS_LOOP,
            PARKED_CLOSURE_ID,
        );
        ParkedSlot::with_frame(frame)
    } else {
        ParkedSlot::default()
    };
    let mut vm = Vm::new(regs, Vec::new(), parked);

    vm.drop_unused_registers();

    assert!(vm.spilled_parked);
    assert!(vm.parked_gen.parked_frame().is_none());
    assert!(vm.regs.is_empty());
    assert_eq!(vm.regs_limit, 0);

    let mut visited_count = 0usize;
    visit_data_roots(&vm, &mut |_| {
        visited_count += 1;
    });
    assert_eq!(visited_count, 0);

    kani::cover!(initial_len > 0 && !had_parked);
    kani::cover!(initial_len > 0 && had_parked);
}

#[kani::proof]
#[kani::unwind(8)]
fn prove_generator_at_zero_and_cold() {
    const N: usize = 2;
    const CAP: usize = 6;
    let initial_len: usize = kani::any();
    let cold_mode: bool = kani::any();
    kani::assume(initial_len <= CAP);

    let mut regs = Vec::from(TAGGED_6);
    regs.truncate(initial_len);
    let arr = if !cold_mode {
        let gen_end: u32 = kani::any();
        let gen_flags: u16 = kani::any();
        let b1: u32 = kani::any();
        let e1: u32 = kani::any();
        let f1: u16 = kani::any();
        kani::assume(gen_end <= CAP as u32);
        kani::assume(b1 <= CAP as u32 && e1 >= b1 && e1 <= CAP as u32);
        [
            make_frame(0, gen_end, gen_flags | FRAME_IS_GENERATOR, CLOSURE_ID_BASE),
            make_frame(b1, e1, f1, CLOSURE_ID_BASE + 1),
        ]
    } else {
        let prev_base: u32 = kani::any();
        let prev_end: u32 = kani::any();
        let cold_end: u32 = kani::any();
        let prev_flags: u16 = kani::any();
        kani::assume(prev_base < prev_end && prev_end <= CAP as u32);
        kani::assume(cold_end >= prev_end && cold_end <= CAP as u32);
        let cold_flags = FRAME_IS_GENERATOR | FRAME_HAS_COLD | FRAME_IS_INVOKE;
        [
            make_frame(prev_base, prev_end, prev_flags, CLOSURE_ID_BASE),
            make_frame(prev_end, cold_end, cold_flags, CLOSURE_ID_BASE + 1),
        ]
    };
    let frames = Vec::from(arr);

    let mut vm = Vm::new(regs, frames, ParkedSlot::default());
    assert_drop_and_visit_contract::<N, CAP>(&mut vm, &TAGGED_6, initial_len);

    let gen_zero_preserved = !cold_mode
        && vm.frames[0].reg_end() > 0
        && !vm.regs.is_empty()
        && vm.regs[0] == TAGGED_6[0];
    let cold_preserves_boundary = cold_mode
        && (vm.frames[0].reg_end() as usize) <= vm.regs.len()
        && vm.regs[(vm.frames[0].reg_end() as usize) - 1]
            == TAGGED_6[(vm.frames[0].reg_end() as usize) - 1];
    let gen_zero_with_gap = !cold_mode
        && (vm.frames[0].reg_end() as usize) < frame_start(&vm.frames[1])
        && (vm.frames[0].reg_end() as usize) < vm.regs.len();

    kani::cover!(gen_zero_preserved);
    kani::cover!(cold_preserves_boundary);
    kani::cover!(gen_zero_with_gap);
}

// Model the for-of generator headroom layout with a scaled 1..=3 slot gap (same interval math
// as LOOP_HEADROOM = 16) so CBMC proves every headroom slot and the owner slot in seconds.
#[kani::proof]
#[kani::unwind(10)]
fn prove_loop_headroom_gap() {
    const N: usize = 2;
    const CAP: usize = 8;
    let caller_end: u32 = kani::any();
    let headroom: u32 = kani::any();
    kani::assume(caller_end >= 1 && caller_end <= 2);
    kani::assume(headroom >= 1 && headroom <= 3);

    let gen_base = caller_end + 1 + headroom;
    let gen_end = gen_base + 1;
    let initial_len: usize = kani::any();
    kani::assume(initial_len >= gen_end as usize && initial_len <= CAP);

    let mut regs = Vec::from(TAGGED_8);
    regs.truncate(initial_len);
    let frames = Vec::from([
        make_frame(0, caller_end, 0, CLOSURE_ID_BASE),
        make_frame(
            gen_base,
            gen_end,
            FRAME_IS_GENERATOR | FRAME_FEEDS_LOOP,
            CLOSURE_ID_BASE + 1,
        ),
    ]);
    let mut vm = Vm::new(regs, frames, ParkedSlot::default());

    assert_drop_and_visit_contract::<N, CAP>(&mut vm, &TAGGED_8, initial_len);

    // Every headroom slot between caller_end and the generator owner slot must be undefined.
    // The generator owner slot at gen_base - 1 must keep its original object value.
    let gap_probe: usize = kani::any();
    kani::assume(gap_probe >= caller_end as usize && gap_probe < (gen_base as usize) - 1);
    assert_eq!(vm.regs[gap_probe], Value::UNDEFINED);
    assert_eq!(
        vm.regs[(gen_base as usize) - 1],
        TAGGED_8[(gen_base as usize) - 1]
    );

    kani::cover!(headroom == 3 && initial_len > vm.regs.len());
    kani::cover!(headroom == 2 && caller_end == 2);
}

#[kani::proof]
#[kani::unwind(8)]
fn prove_overlap_back_to_back_and_tail() {
    const N: usize = 2;
    const CAP: usize = 6;
    const MAX_BOUND: u32 = 8;
    let initial_len: usize = kani::any();
    kani::assume(initial_len <= CAP);

    let mut regs = Vec::from(TAGGED_6);
    regs.truncate(initial_len);
    let frames = build_symbolic_frames::<N>(MAX_BOUND);
    let mut vm = Vm::new(regs, frames, ParkedSlot::default());

    assert_drop_and_visit_contract::<N, CAP>(&mut vm, &TAGGED_6, initial_len);

    let leading_gap = frame_start(&vm.frames[0]) > 0 && !vm.regs.is_empty();
    let back_to_back = !vm.frames[1].has_flag(FRAME_IS_GENERATOR)
        && vm.frames[1].reg_base() == vm.frames[0].reg_end()
        && vm.frames[0].reg_end() > vm.frames[0].reg_base();
    let inner_ends_before_outer_and_tail = vm.frames[1].reg_base() < vm.frames[0].reg_end()
        && vm.frames[1].reg_end() < vm.frames[0].reg_end()
        && initial_len > vm.frames[0].reg_end() as usize;
    let clamped_past_regs = (vm.frames[1].reg_end() as usize) > initial_len;

    kani::cover!(leading_gap);
    kani::cover!(back_to_back);
    kani::cover!(inner_ends_before_outer_and_tail);
    kani::cover!(clamped_past_regs);
}
