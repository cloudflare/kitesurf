// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls that stay in the interpreter loop. Each looks the callee up once and hands the loop
//! what it found, because a short function costs less than finding its parts again.

use crate::atom::Atom;
use crate::builtins::function::{FLAG_BOUND, FLAG_BOUND_ARGS};
use crate::compiler::bytecode::{ChunkStorage, Entry, IcKind, PicEntry, WIDE_SLOT_BASE};
use crate::heap::{ElementsKind, FLAG_CTOR, FLAG_INLINE_BOUND, FLAG_INLINE_UPVALS, ObjectKind};
use crate::value::{ChunkId, ElementsId, ObjectId, ShapeId, Value};

use super::super::Vm;
use super::super::dispatch_cold::{Resume, active_chunk_body, active_ic};
use super::super::frame::{CallFrame, FRAME_IS_ASYNC};
use super::super::ic::{Found, header_word, is_own, own_value, probe_or_search, watch};
use super::super::prop_policy::{
    computes_properties, creates_on_first_use, is_global, is_kind_computed_atom,
};
use super::super::property::{is_integer_indexed, shape_has_prop};
use super::super::slot::slot_dispatch;
use super::cache::{METHOD_MASK, MethodSlotState};
use super::leave::PackedResume;
use super::start::{
    Place, Target, closure_parts, find, push, push_bound_args, target_cached, target_cached_parts,
};
use super::CallSite;

pub(crate) enum FastCall {
    Pushed(Resume),
    Other(u32),
}

/// Result of entering a cached inherited method target or falling back to its slow path.
/// Distinguishes a pushed frame, a depth-overflow callee, and a cache miss.
pub(crate) enum ProtoMethodCall {
    Pushed(Resume),
    Callee(Value),
    Miss,
}

#[inline(always)]
fn try_forward_method(
    vm: &mut Vm,
    callee: ObjectId,
    receiver: Value,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> Option<Resume> {
    if Some(callee) != vm.intrinsics.function_apply {
        return None;
    }
    let recv_id = receiver.as_object()?;
    let &[payload, word] = vm.heap.cells.get(recv_id.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::Closure as u64
        || (word as u16) & (FLAG_CTOR | FLAG_BOUND) != 0
    {
        return None;
    }
    let marks = u64::from((word as u16) & FLAG_INLINE_UPVALS) << 16;
    let site = u64::from(a) | (u64::from(argc) << 8) | marks | (u64::from(resume_pc) << 32);
    push_apply_fast(vm, recv_id.raw(), payload, site).into_option()
}

/// Pushes a plain JS closure frame when the callee needs no cold state, and tells the loop where
/// to continue. `FastCall::Other` leaves everything as it was.
#[inline(always)]
pub(crate) fn push_closure_fast<const METHOD: bool>(
    vm: &mut Vm,
    callee: Value,
    receiver: Value,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> FastCall {
    let Some(mut callee) = callee.as_object() else {
        return FastCall::Other(0);
    };
    let Some(&[payload, word]) = vm.heap.cells.get(callee.raw() as usize + 1) else {
        return FastCall::Other(0);
    };
    let kind = (word >> 16) & 0xFF;
    if kind != ObjectKind::Closure as u64 {
        if kind != ObjectKind::NativeFn as u64 {
            return FastCall::Other(0);
        }
        let shortcut = (payload >> 32) as u32;
        if METHOD
            && shortcut == super::native::Shortcut::FORWARD.0
            && let Some(resume) = try_forward_method(vm, callee, receiver, a, argc, resume_pc)
        {
            return FastCall::Pushed(resume);
        }
        return FastCall::Other(shortcut);
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return FastCall::Other(0);
    };
    if depth >= caller.call_depth(limit) {
        return FastCall::Other(0);
    }
    let caller_base = caller.reg_base() as usize;
    let mut index = payload as u32;
    let Some(mut chunk) = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new)
    else {
        return FastCall::Other(0);
    };
    let mut marks = word as u16;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        if marks & FLAG_CTOR != 0 {
            return FastCall::Other(0);
        }
        if !METHOD && marks & (FLAG_INLINE_BOUND | FLAG_BOUND_ARGS) == FLAG_INLINE_BOUND {
            let Some(target_id) = ObjectId::from_raw(index) else {
                return FastCall::Other(0);
            };
            let Some(&[this_bits, _]) = vm.heap.cells.get(callee.raw() as usize + 2) else {
                return FastCall::Other(0);
            };
            let Some(&[t_payload, t_word]) = vm.heap.cells.get(target_id.raw() as usize + 1) else {
                return FastCall::Other(0);
            };
            if (t_word >> 16) & 0xFF != ObjectKind::Closure as u64
                || (t_word as u16) & (FLAG_CTOR | FLAG_BOUND) != 0
            {
                return FastCall::Other(0);
            }
            let Some(t_chunk) =
                core::num::NonZeroU32::new((t_payload >> 32) as u32).map(ChunkId::new)
            else {
                return FastCall::Other(0);
            };
            let this = Value(this_bits);
            let Some(slot) = vm.regs.get_mut(caller_base + usize::from(a) + 1) else {
                return FastCall::Other(0);
            };
            *slot = this;
            callee = target_id;
            index = t_payload as u32;
            chunk = t_chunk;
            marks = t_word as u16;
        } else {
            let callee_target = u64::from(callee.raw()) | (u64::from(index) << 32);
            let site = u64::from(a)
                | (u64::from(argc) << 8)
                | (u64::from(marks) << 16)
                | (u64::from(resume_pc) << 32);
            let resumed = if marks & FLAG_BOUND_ARGS != 0 {
                push_bound_args(vm, callee_target, caller_base as u32, site)
            } else {
                push_bound_fast(vm, callee_target, caller_base as u32, site)
            };
            return match resumed.into_option() {
                Some(resume) => FastCall::Pushed(resume),
                None => FastCall::Other(0),
            };
        }
    }
    let Some(target) = target_cached(vm, callee, index, chunk, marks) else {
        return FastCall::Other(0);
    };
    let site = CallSite {
        caller_base,
        a,
        argc,
        instr_pc: 0,
        resume_pc,
    };
    let Some(frame) = push_target::<true, METHOD>(vm, &target, receiver, site) else {
        return FastCall::Other(0);
    };
    FastCall::Pushed(Resume::at_code(vm, &frame, target.code))
}

/// Pushes a cached inherited method target without rechecking CONVERTS_THIS on object receivers.
/// One frame borrow keeps the depth check and caller PC update in a single load.
#[inline(always)]
fn push_proto_method_target(
    vm: &mut Vm,
    target: &Target,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> ProtoMethodCall {
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last_mut() else {
        return ProtoMethodCall::Miss;
    };
    if depth >= caller.call_depth(limit) {
        return ProtoMethodCall::Callee(Value::from_object(target.closure));
    }
    let base = caller.reg_base() as usize + usize::from(a) + 1;
    caller.set_pc_with_upvals_len(resume_pc, super::super::slot::active_upvals_len());
    let place = Place {
        ret_dst: u16::from(a),
        flags: 0,
        ..Place::new(base, usize::from(argc))
    };
    let frame = push(vm, target, place);
    ProtoMethodCall::Pushed(Resume::at_code(vm, &frame, target.code))
}

/// Packed-return variant of inherited method entry for the polymorphic PIC fast path.
/// Avoids building Resume through memory and skips CONVERTS_THIS on object receivers.
#[inline(always)]
fn push_proto_method_target_packed(
    vm: &mut Vm,
    target: &Target,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> PackedResume {
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last_mut() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let base = caller.reg_base() as usize + usize::from(a) + 1;
    caller.set_pc_with_upvals_len(resume_pc, super::super::slot::active_upvals_len());
    let place = Place {
        ret_dst: u16::from(a),
        flags: 0,
        ..Place::new(base, usize::from(argc))
    };
    let frame = push(vm, target, place);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

// High bit of `slot` telling `push_proto_method_miss` the `apply` sentinel already matched.
// Valid method slots are `< METHOD_LEN` (512), so bit 31 is always free on miss entry.
const APPLY_VERIFIED_BIT: u32 = 1 << 31;

/// Enters a monomorphic inherited JS method by borrowing its cached entry in place.
/// No 64-byte copy or prototype lookup runs on the hit path.
#[inline(always)]
pub(crate) fn push_proto_method_fast(
    vm: &mut Vm,
    id: ObjectId,
    slot: usize,
    site: u64,
) -> ProtoMethodCall {
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let ic_index = (site >> 16) as u8;
    let resume_pc = (site >> 32) as u32;
    let atom = active_ic(vm, ic_index).atom;
    let mut miss_slot = slot as u32;
    let target = vm.call_cache.methods_ref().and_then(|entries| {
        let cached = &entries[slot & METHOD_MASK];
        let cells = vm.heap.cells.as_ptr() as *mut u64;
        let word0 = header_word(cells, id, 0);
        let atom_epoch =
            (u64::from(vm.heap.shapes.global_proto_epoch_u32()) << 32) | u64::from(atom.0);
        if cached.expected_word0 != word0
            || cached.atom_epoch != atom_epoch
            || cached.code_epoch != vm.chunks.evictions()
        {
            return None;
        }
        let Some(chunk) = cached.chunk else {
            if cached.closure.is_some() {
                miss_slot |= APPLY_VERIFIED_BIT;
            }
            return None;
        };
        let closure = cached.closure?;
        Some(Target {
            chunk,
            closure,
            entry: cached.entry,
            body: cached.body,
            code: cached.code,
            upvals: cached.upvals,
            upvals_len: cached.upvals_len,
        })
    });
    let Some(target) = target else {
        return match push_proto_method_miss(vm, id.raw(), miss_slot, site).into_option() {
            Some(resume) => ProtoMethodCall::Pushed(resume),
            None => {
                let callee = vm.call_cache.take_refill_callee();
                if callee.is_empty() {
                    ProtoMethodCall::Miss
                } else {
                    ProtoMethodCall::Callee(callee)
                }
            }
        };
    };
    push_proto_method_target(vm, &target, a, argc, resume_pc)
}

// Polymorphic inherited method entry scans up to eight PIC shapes with four unrolled slots.
// Out-of-line body keeps Wasm run_u32 free of loop stack checks and spills.
slot_dispatch! {
    pub(crate) fn push_poly_method_fast -> (
        push_poly_method_fast_slot,
        push_poly_method_fast_slow,
        push_poly_method_fast_body
    )(vm: &mut Vm, id_raw: u32, pic_index: u32, site: u64) -> PackedResume
}

/// Handles inherited, own, and prototype-constant method PIC entries without prototype walks.
/// Non-closure callees return none so the caller can dispatch native shortcuts.
#[inline(always)]
fn push_poly_method_fast_body(vm: &mut Vm, id_raw: u32, pic_index: u32, site: u64) -> PackedResume {
    let Some(id) = ObjectId::from_raw(id_raw) else {
        return PackedResume::NONE;
    };
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let ic_index = (site >> 16) as u8;
    let resume_pc = (site >> 32) as u32;
    let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    let word0 = header_word(cells, id, 0);
    let shape = word0 as u32;
    let Some(table) = active_chunk_body(vm).pics.get(pic_index as usize) else {
        return PackedResume::NONE;
    };
    let sa = &table.shape_aux;
    let (idx, shape_aux) = if sa[0] as u32 == shape {
        (0usize, sa[0])
    } else if sa[1] as u32 == shape {
        (1usize, sa[1])
    } else if sa[1] == PicEntry::EMPTY_SHAPE_AUX {
        return PackedResume::NONE;
    } else if sa[2] as u32 == shape {
        (2usize, sa[2])
    } else if sa[2] == PicEntry::EMPTY_SHAPE_AUX {
        return PackedResume::NONE;
    } else if sa[3] as u32 == shape {
        (3usize, sa[3])
    } else if sa[3] == PicEntry::EMPTY_SHAPE_AUX {
        return PackedResume::NONE;
    } else {
        let mut found = None;
        let mut i = 4usize;
        while i < sa.len() {
            let entry = sa[i];
            if entry as u32 == shape {
                found = Some((i, entry));
                break;
            }
            if entry == PicEntry::EMPTY_SHAPE_AUX {
                break;
            }
            i += 1;
        }
        let Some(pair) = found else {
            return PackedResume::NONE;
        };
        pair
    };
    let aux = (shape_aux >> 32) as u32;
    let kind = aux & 0xFF;
    let slot_or_target = table.slot_or_target[idx];
    if kind == IcKind::ProtoMethod as u32 {
        let atom = active_ic(vm, ic_index).atom;
        let atom_epoch =
            (u64::from(vm.heap.shapes.global_proto_epoch_u32()) << 32) | u64::from(atom.0);
        let evictions = vm.chunks.evictions();
        if let Some(entries) = vm.call_cache.methods_ref() {
            let cached = &entries[(slot_or_target as usize) & METHOD_MASK];
            if cached.expected_word0 == word0 && cached.atom_epoch == atom_epoch {
                if let (Some(chunk), Some(closure)) = (cached.chunk, cached.closure)
                    && cached.code_epoch == evictions
                {
                    let target = Target {
                        chunk,
                        closure,
                        entry: cached.entry,
                        body: cached.body,
                        code: cached.code,
                        upvals: cached.upvals,
                        upvals_len: cached.upvals_len,
                    };
                    return push_proto_method_target_packed(vm, &target, a, argc, resume_pc);
                }
                if cached.chunk.is_none()
                    && cached.closure.is_some()
                    && cached.closure == vm.intrinsics.function_apply
                {
                    return push_apply_cached_body(vm, id, site);
                }
            }
        }
        return refill_proto_method_with_shape::<false>(
            vm,
            id,
            ShapeId(shape),
            slot_or_target as usize,
            site,
        );
    }
    if is_own(aux) {
        let word3 = header_word(cells, id, 3);
        let callee = own_value(vm, cells, id, word3, slot_or_target & 0x7FFF);
        if !callee.is_empty() {
            return match push_closure_fast::<true>(
                vm,
                callee,
                Value::from_object(id),
                a,
                argc,
                resume_pc,
            ) {
                FastCall::Pushed(resume) => PackedResume::some(resume),
                FastCall::Other(_) => PackedResume::NONE,
            };
        }
    }
    if kind == IcKind::ProtoConst as u32 {
        let Some(proto) = ObjectId::from_raw((word0 >> 32) as u32) else {
            return PackedResume::NONE;
        };
        let atom = active_ic(vm, ic_index).atom;
        let mut callee = Value::EMPTY;
        if slot_or_target != super::super::ic::NO_HOLDER.0
            && header_word(cells, proto, 0) as u32 == slot_or_target
        {
            let proto_word3 = header_word(cells, proto, 3);
            callee = own_value(vm, cells, proto, proto_word3, aux >> 8);
        }
        if callee.is_empty() {
            callee = probe_or_search(vm, proto, atom);
        }
        if !callee.is_empty() {
            return match push_closure_fast::<true>(
                vm,
                callee,
                Value::from_object(id),
                a,
                argc,
                resume_pc,
            ) {
                FastCall::Pushed(resume) => PackedResume::some(resume),
                FastCall::Other(_) => PackedResume::NONE,
            };
        }
    }
    PackedResume::NONE
}

slot_dispatch! {
    fn push_proto_method_miss -> (
        push_proto_method_miss_slot,
        push_proto_method_miss_slow,
        push_proto_method_miss_body
    )(vm: &mut Vm, id_raw: u32, slot: u32, site: u64) -> PackedResume
}

#[inline(always)]
fn push_proto_method_miss_body(vm: &mut Vm, id_raw: u32, slot: u32, site: u64) -> PackedResume {
    let Some(id) = ObjectId::from_raw(id_raw) else {
        return PackedResume::NONE;
    };
    if slot & APPLY_VERIFIED_BIT != 0 {
        if let Some(resume) = push_apply_cached_body(vm, id, site).into_option() {
            return PackedResume::some(resume);
        }
        if let Some(apply_fn) = vm.intrinsics.function_apply {
            vm.call_cache
                .set_refill_callee(Value::from_object(apply_fn));
        }
        return PackedResume::NONE;
    }
    refill_proto_method_cold(vm, id, slot, site)
}

/// Refills a monomorphic method slot after an epoch miss or GC sweep.
/// Reuses the active IC shape so the entry can be validated without a property miss.
#[cold]
#[inline(never)]
fn refill_proto_method_cold(vm: &mut Vm, id: ObjectId, slot: u32, site: u64) -> PackedResume {
    let ic_index = (site >> 16) as u8;
    let shape = active_ic(vm, ic_index).shape;
    refill_proto_method_with_shape::<true>(vm, id, shape, slot as usize, site)
}

/// Resolves and records a plain resident closure target for one receiver shape and prototype.
/// Refuses another live prototype for the same shape so demotion happens in the IC instead.
fn refill_proto_method_with_shape<const MONO: bool>(
    vm: &mut Vm,
    id: ObjectId,
    expected_shape: ShapeId,
    slot: usize,
    site: u64,
) -> PackedResume {
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let ic_index = (site >> 16) as u8;
    let resume_pc = (site >> 32) as u32;
    let atom = active_ic(vm, ic_index).atom;
    let header = vm.heap.header(id);
    if header.shape != expected_shape
        || header.shape == ShapeId::DICT
        || computes_properties(header)
        || creates_on_first_use(vm, header, atom)
        || shape_has_prop(vm, header.shape, atom)
        || atom == Atom::NAME
        || atom == Atom::PROTOTYPE
        || (atom == Atom::LENGTH
            && (header.kind == ObjectKind::Array || is_integer_indexed(vm, id)))
    {
        return PackedResume::NONE;
    }
    let Some(proto) = header.proto else {
        return PackedResume::NONE;
    };
    let code_epoch = vm.chunks.evictions();
    if code_epoch == u32::MAX {
        return PackedResume::NONE;
    }
    let state = vm.call_cache.method_slot_state(
        slot,
        atom,
        header.shape,
        proto,
        vm.heap.shapes.global_proto_epoch_u32(),
        code_epoch,
    );
    if state == MethodSlotState::OtherLiveProto
        || is_global(vm, proto)
        || is_kind_computed_atom(vm, atom)
    {
        return PackedResume::NONE;
    }
    let Some(Found::Data(value)) = super::super::ic::find(vm, proto, atom) else {
        return PackedResume::NONE;
    };
    let Some(callee_id) = value.as_object() else {
        return PackedResume::NONE;
    };
    if Some(callee_id) == vm.intrinsics.function_apply
        && header.kind == ObjectKind::Closure
        && header.flags & (FLAG_CTOR | FLAG_BOUND) == 0
    {
        watch(vm, proto, None);
        let proto_epoch = vm.fresh_global_proto_epoch_u32();
        let code_epoch = vm.chunks.evictions();
        if code_epoch == u32::MAX {
            return PackedResume::NONE;
        }
        if !vm.call_cache.record_apply_method_at(
            slot,
            header.shape,
            proto,
            atom,
            proto_epoch,
            code_epoch,
            callee_id,
        ) {
            return PackedResume::NONE;
        }
        let resumed = push_apply_cached_body(vm, id, site);
        if let Some(resume) = resumed.into_option() {
            return PackedResume::some(resume);
        }
        if MONO {
            vm.call_cache
                .set_refill_callee(Value::from_object(callee_id));
        }
        return PackedResume::NONE;
    }
    let Some((_, callee_chunk, marks)) = closure_parts(vm, callee_id) else {
        return PackedResume::NONE;
    };
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return PackedResume::NONE;
    }
    let resident = vm.chunks.get(callee_chunk).is_some_and(
        |entry| matches!(&entry.storage, ChunkStorage::Resident(body) if body.lazy_id().is_none()),
    );
    if !resident {
        return PackedResume::NONE;
    }
    let Some(target) = super::find_plain(vm, callee_id) else {
        return PackedResume::NONE;
    };
    watch(vm, proto, None);
    let proto_epoch = vm.fresh_global_proto_epoch_u32();
    let code_epoch = vm.chunks.evictions();
    if code_epoch == u32::MAX {
        return PackedResume::NONE;
    }
    if !vm.call_cache.record_method_at(
        slot,
        header.shape,
        proto,
        atom,
        proto_epoch,
        code_epoch,
        target,
    ) {
        return PackedResume::NONE;
    }
    let resumed = push_proto_method_target_packed(vm, &target, a, argc, resume_pc);
    if MONO && resumed.into_option().is_none() {
        vm.call_cache
            .set_refill_callee(Value::from_object(target.closure));
    }
    resumed
}

slot_dispatch! {
    pub(crate) fn push_fn_call_fast -> (
        push_fn_call_fast_slot,
        push_fn_call_fast_slow,
        push_fn_call_fast_body
    )(vm: &mut Vm, caller_base: u32, site: u64) -> PackedResume
}

#[cold]
#[inline(never)]
fn shift_tail_many(win: &mut [Value], this: Value) {
    win.copy_within(2.., 1);
    win[0] = this;
}

#[inline(always)]
fn bound_this_val(global_object: Option<ObjectId>, entry: Entry, this: Value) -> Option<Value> {
    if !entry.has(Entry::CONVERTS_THIS) || this.is_object() {
        return Some(this);
    }
    if this.is_nullish() {
        global_object.map(Value::from_object)
    } else {
        None
    }
}

#[inline(always)]
fn push_fn_call_fast_body(vm: &mut Vm, caller_base: u32, site: u64) -> PackedResume {
    let a = site as u8;
    let argc = (site >> 8) as u8;
    if usize::from(argc) > MAX_APPLY_ARGS {
        return PackedResume::NONE;
    }
    let resume_pc = (site >> 32) as u32;
    let base = caller_base as usize + usize::from(a) + 1;
    let len = 1 + usize::from(argc);
    let Some(win) = vm.regs.get_mut(base..base + len) else {
        return PackedResume::NONE;
    };
    let Some(id) = win[0].as_object() else {
        return PackedResume::NONE;
    };
    let Some(&[payload, word]) = vm.heap.cells.get(id.raw() as usize + 1) else {
        return PackedResume::NONE;
    };
    if (word >> 16) & 0xFF != ObjectKind::Closure as u64
        || (word as u16) & (FLAG_CTOR | FLAG_BOUND) != 0
    {
        return PackedResume::NONE;
    }
    let Some(chunk) = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new) else {
        return PackedResume::NONE;
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last_mut() else {
        return PackedResume::NONE;
    };
    debug_assert_eq!(caller.reg_base(), caller_base);
    if depth >= limit || caller.reg_end().wrapping_sub(caller_base) > WIDE_SLOT_BASE as u32 {
        return PackedResume::NONE;
    }
    let Some(target) = target_cached_parts(
        &mut vm.chunks,
        &mut vm.call_cache,
        &vm.heap,
        id,
        payload as u32,
        chunk,
        word as u16,
    ) else {
        return PackedResume::NONE;
    };
    let raw_this = if argc == 0 { Value::UNDEFINED } else { win[1] };
    let Some(this) = bound_this_val(vm.global_object, target.entry, raw_this) else {
        return PackedResume::NONE;
    };
    match argc {
        0 | 1 => win[0] = this,
        2 => {
            win[0] = this;
            win[1] = win[2];
        }
        3 => {
            win[0] = this;
            win[1] = win[2];
            win[2] = win[3];
        }
        4 => {
            win[0] = this;
            win[1] = win[2];
            win[2] = win[3];
            win[3] = win[4];
        }
        _ => shift_tail_many(win, this),
    }
    caller.set_pc_with_upvals_len(resume_pc, super::super::slot::active_upvals_len());
    const ASYNC_SHIFT: u32 = Entry::ASYNC_SYNC.trailing_zeros() - FRAME_IS_ASYNC.trailing_zeros();
    let flags = ((target.entry.raw() >> ASYNC_SHIFT) as u16) & FRAME_IS_ASYNC;
    let place = Place {
        ret_dst: u16::from(a),
        flags,
        ..Place::new(base, usize::from(argc.saturating_sub(1)))
    };
    let frame = push(vm, &target, place);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
pub(super) fn resolve_bound_callee(
    vm: &mut Vm,
    target_id: ObjectId,
    this: Value,
) -> Option<(Target, Value)> {
    let (target_index, chunk, marks) = closure_parts(vm, target_id)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, target_id, target_index, chunk, marks)?;
    if target.entry.has(Entry::ASYNC_SYNC) {
        return None;
    }
    let this = bound_this(vm, target.entry, this)?;
    Some((target, this))
}

slot_dispatch! {
    fn push_bound_fast -> (
        push_bound_fast_slot,
        push_bound_fast_slow,
        push_bound_fast_body
    )(vm: &mut Vm, callee_target: u64, caller_base: u32, site: u64) -> PackedResume
}

#[cold]
#[inline(never)]
fn read_spilled_bound_zero(vm: &Vm, index: u32) -> Option<(ObjectId, Value)> {
    let data = vm.heap.closures.get_raw(index).copied()?;
    let target_id = data.env?;
    let this = match data.home {
        Some(object) => Value::from_object(object),
        None => {
            let upvals = vm.heap.upval_lists.slice_small(data.upvalues);
            let cell = upvals.get(1)?;
            vm.heap.upvalues.get_raw(cell.raw())?.value()
        }
    };
    Some((target_id, this))
}

/// Enters a bound plain closure with no bound arguments without leaving `run_u32`.
/// Reads inline Class1 bound cells directly and outlines spilled `ClosureData` lookups.
#[inline(always)]
fn push_bound_fast_body(
    vm: &mut Vm,
    callee_target: u64,
    caller_base: u32,
    site: u64,
) -> PackedResume {
    let callee_raw = callee_target as u32;
    let index = (callee_target >> 32) as u32;
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let marks = (site >> 16) as u16;
    let resume_pc = (site >> 32) as u32;
    let (target_id, this) = if marks & FLAG_INLINE_BOUND != 0 {
        let Some(target_id) = ObjectId::from_raw(index) else {
            return PackedResume::NONE;
        };
        let Some(&[this_bits, _]) = vm.heap.cells.get(callee_raw as usize + 2) else {
            return PackedResume::NONE;
        };
        (target_id, Value(this_bits))
    } else {
        let Some(pair) = read_spilled_bound_zero(vm, index) else {
            return PackedResume::NONE;
        };
        pair
    };
    let Some((target, this)) = resolve_bound_callee(vm, target_id, this) else {
        return PackedResume::NONE;
    };
    let base = caller_base as usize + usize::from(a) + 1;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc_with_upvals_len(resume_pc, super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(base, usize::from(argc))
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = this;
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
fn bound_this(vm: &Vm, entry: Entry, this: Value) -> Option<Value> {
    bound_this_val(vm.global_object, entry, this)
}

const MAX_APPLY_ARGS: usize = 8;

#[derive(Clone, Copy)]
pub(super) enum ApplyArgs {
    Zero,
    One(Value),
    Two(Value, Value),
    Three(Value, Value, Value),
    More(ElementsId, usize),
}

impl ApplyArgs {
    #[inline(always)]
    pub(super) const fn len(self) -> usize {
        match self {
            Self::Zero => 0,
            Self::One(_) => 1,
            Self::Two(_, _) => 2,
            Self::Three(..) => 3,
            Self::More(_, count) => count,
        }
    }
}

/// Enters a plain closure through `Function.prototype.call` for 3..=8 arguments in place.
/// Returns `bool` without building `Resume` because `call_known` re-enters `run_u32` via `Caught`.
#[inline(never)]
pub(super) fn push_call_more(
    vm: &mut Vm,
    limit: usize,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> bool {
    if argc < 3
        || usize::from(argc) > MAX_APPLY_ARGS
        || vm.frames.len() >= vm.top_frame().map_or(0, |f| f.call_depth(limit))
    {
        return false;
    }
    let window = caller_base + usize::from(a);
    let end = window + 2 + usize::from(argc);
    if end > vm.regs.len() {
        return false;
    }
    let Some(target_id) = vm.regs[window + 1].as_object() else {
        return false;
    };
    let Some((target_index, chunk, marks)) = closure_parts(vm, target_id) else {
        return false;
    };
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return false;
    }
    let Some(target) = target_cached(vm, target_id, target_index, chunk, marks) else {
        return false;
    };
    if target.entry.has(Entry::ASYNC_SYNC) {
        return false;
    }
    let Some(this) = bound_this(vm, target.entry, vm.regs[window + 2]) else {
        return false;
    };
    let count = usize::from(argc - 1);
    if count == 2 {
        vm.regs[window + 2] = vm.regs[window + 3];
        vm.regs[window + 3] = vm.regs[window + 4];
    } else if count == 3 {
        vm.regs[window + 2] = vm.regs[window + 3];
        vm.regs[window + 3] = vm.regs[window + 4];
        vm.regs[window + 4] = vm.regs[window + 5];
    } else {
        vm.regs.copy_within(window + 3..end, window + 2);
    }
    vm.regs[window + 1] = this;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(window + 1, count)
    };
    push(vm, &target, place);
    true
}

slot_dispatch! {
    fn push_apply_fast -> (
        push_apply_fast_slot,
        push_apply_fast_slow,
        push_apply_fast_body
    )(vm: &mut Vm, target_raw: u32, payload: u64, site: u64) -> PackedResume
}

#[inline(always)]
fn push_apply_fast_body(vm: &mut Vm, target_raw: u32, payload: u64, site: u64) -> PackedResume {
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let resume_pc = (site >> 32) as u32;
    let Some(id) = ObjectId::from_raw(target_raw) else {
        return PackedResume::NONE;
    };
    let Some(chunk) = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new) else {
        return PackedResume::NONE;
    };
    let (limit, depth) = (vm.heap.call_limit(), vm.frames.len());
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let caller_base = caller.reg_base() as usize;
    let base = caller_base + usize::from(a) + 1;
    let (this, list) = match argc {
        0 => (Value::UNDEFINED, Value::UNDEFINED),
        1 => {
            let Some(&this) = vm.regs.get(base + 1) else {
                return PackedResume::NONE;
            };
            (this, Value::UNDEFINED)
        }
        _ => {
            let Some(&[this, list]) = vm.regs.get(base + 1..base + 3) else {
                return PackedResume::NONE;
            };
            (this, list)
        }
    };
    let Some(target) = target_cached(vm, id, payload as u32, chunk, (site >> 16) as u16) else {
        return PackedResume::NONE;
    };
    if target.entry.has(Entry::ASYNC_SYNC) {
        return PackedResume::NONE;
    }
    let Some(this) = bound_this(vm, target.entry, this) else {
        return PackedResume::NONE;
    };
    let args = if list.is_nullish() {
        ApplyArgs::Zero
    } else {
        let Some(args) = read_apply_args(vm, list) else {
            return PackedResume::NONE;
        };
        args
    };
    let count = args.len();
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
        let len = super::super::slot::active_upvals_len();
        caller.set_pc_with_upvals_len(resume_pc, len);
    }
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(base, count)
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = this;
    write_apply_args(vm, base + 1, args);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
fn push_apply_cached_body(vm: &mut Vm, id: ObjectId, site: u64) -> PackedResume {
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let resume_pc = (site >> 32) as u32;
    let Some(&[payload, word]) = vm.heap.cells.get(id.raw() as usize + 1) else {
        return PackedResume::NONE;
    };
    if (word >> 16) & 0xFF != ObjectKind::Closure as u64
        || (word as u16) & (FLAG_CTOR | FLAG_BOUND) != 0
    {
        return PackedResume::NONE;
    }
    let Some(chunk) = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new) else {
        return PackedResume::NONE;
    };
    let (limit, depth) = (vm.heap.call_limit(), vm.frames.len());
    let Some(caller) = vm.frames.last_mut() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let caller_base = caller.reg_base() as usize;
    let base = caller_base + usize::from(a) + 1;
    let (this, list) = if argc >= 2 {
        let Some(&[this, list]) = vm.regs.get(base + 1..base + 3) else {
            return PackedResume::NONE;
        };
        (this, list)
    } else if argc == 1 {
        let Some(&this) = vm.regs.get(base + 1) else {
            return PackedResume::NONE;
        };
        (this, Value::UNDEFINED)
    } else {
        (Value::UNDEFINED, Value::UNDEFINED)
    };
    let Some(target) = target_cached_parts(
        &mut vm.chunks,
        &mut vm.call_cache,
        &vm.heap,
        id,
        payload as u32,
        chunk,
        word as u16,
    ) else {
        return PackedResume::NONE;
    };
    if target.entry.has(Entry::ASYNC_SYNC) {
        return PackedResume::NONE;
    }
    let Some(this) = bound_this_val(vm.global_object, target.entry, this) else {
        return PackedResume::NONE;
    };
    let args = if list.is_nullish() {
        ApplyArgs::Zero
    } else {
        let Some(args) = read_apply_args_heap(&vm.heap, list) else {
            return PackedResume::NONE;
        };
        args
    };
    caller.set_pc_with_upvals_len(resume_pc, super::super::slot::active_upvals_len());
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(base, args.len())
    };
    let frame = push(vm, &target, place);
    match args {
        ApplyArgs::Zero => vm.regs[base] = this,
        ApplyArgs::One(v0) => {
            if let Some(dst) = vm.regs.get_mut(base..base + 2) {
                dst[0] = this;
                dst[1] = v0;
            }
        }
        ApplyArgs::Two(v0, v1) => {
            if let Some(dst) = vm.regs.get_mut(base..base + 3) {
                dst[0] = this;
                dst[1] = v0;
                dst[2] = v1;
            }
        }
        ApplyArgs::Three(v0, v1, v2) => {
            if let Some(dst) = vm.regs.get_mut(base..base + 4) {
                dst[0] = this;
                dst[1] = v0;
                dst[2] = v1;
                dst[3] = v2;
            }
        }
        ApplyArgs::More(elements, count) => {
            vm.regs[base] = this;
            super::copy_elements_to_regs(vm, elements, base + 1, count);
        }
    }
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
pub(super) fn read_apply_args(vm: &Vm, list: Value) -> Option<ApplyArgs> {
    read_apply_args_heap(&vm.heap, list)
}

#[inline(always)]
fn read_apply_args_heap(heap: &crate::heap::Heap, list: Value) -> Option<ApplyArgs> {
    let id = list.as_object()?;
    let (word0, word1, word3) = heap.array_header_words(id)?;
    if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 || word0 as u32 != ShapeId::DENSE_ARRAY.0
    {
        return None;
    }
    let Some(elements) = ElementsId::from_raw(word1 as u32) else {
        return Some(ApplyArgs::Zero);
    };
    match heap.elements.get(elements)? {
        ElementsKind::InlineI32 { len, data } => match *len {
            1 => Some(ApplyArgs::One(Value::from_i32(data[0]))),
            2 => Some(ApplyArgs::Two(
                Value::from_i32(data[0]),
                Value::from_i32(data[1]),
            )),
            3 => Some(ApplyArgs::Three(
                Value::from_i32(data[0]),
                Value::from_i32(data[1]),
                Value::from_i32(data[2]),
            )),
            0 => Some(ApplyArgs::Zero),
            _ => None,
        },
        ElementsKind::InlineValue(value) => Some(ApplyArgs::One(*value)),
        ElementsKind::Empty => Some(ApplyArgs::Zero),
        ElementsKind::PackedI32(items) => match items.as_slice() {
            [] => Some(ApplyArgs::Zero),
            &[a] => Some(ApplyArgs::One(Value::from_i32(a))),
            &[a, b] => Some(ApplyArgs::Two(Value::from_i32(a), Value::from_i32(b))),
            &[a, b, c] => Some(ApplyArgs::Three(
                Value::from_i32(a),
                Value::from_i32(b),
                Value::from_i32(c),
            )),
            _ if items.len() <= MAX_APPLY_ARGS => Some(ApplyArgs::More(elements, items.len())),
            _ => None,
        },
        ElementsKind::PackedF64(items) => match items.as_slice() {
            [] => Some(ApplyArgs::Zero),
            &[a] => Some(ApplyArgs::One(Value::from_f64(a))),
            &[a, b] => Some(ApplyArgs::Two(Value::from_f64(a), Value::from_f64(b))),
            &[a, b, c] => Some(ApplyArgs::Three(
                Value::from_f64(a),
                Value::from_f64(b),
                Value::from_f64(c),
            )),
            _ if items.len() <= MAX_APPLY_ARGS => Some(ApplyArgs::More(elements, items.len())),
            _ => None,
        },
        ElementsKind::PackedValues(items) => match items.as_slice() {
            [] => Some(ApplyArgs::Zero),
            &[a] if !a.is_empty() => Some(ApplyArgs::One(a)),
            &[a, b] if !a.is_empty() && !b.is_empty() => Some(ApplyArgs::Two(a, b)),
            &[a, b, c] if !a.is_empty() && !b.is_empty() && !c.is_empty() => {
                Some(ApplyArgs::Three(a, b, c))
            }
            _ if items.len() <= MAX_APPLY_ARGS && !items.iter().any(|v| v.is_empty()) => {
                Some(ApplyArgs::More(elements, items.len()))
            }
            _ => None,
        },
        ElementsKind::Sparse(_) => None,
    }
}

#[inline(always)]
pub(super) fn write_apply_args(vm: &mut Vm, first: usize, args: ApplyArgs) {
    match args {
        ApplyArgs::Zero => {}
        ApplyArgs::One(v0) => vm.regs[first] = v0,
        ApplyArgs::Two(v0, v1) => {
            vm.regs[first] = v0;
            vm.regs[first + 1] = v1;
        }
        ApplyArgs::Three(v0, v1, v2) => {
            if let Some(dst) = vm.regs.get_mut(first..first + 3) {
                dst[0] = v0;
                dst[1] = v1;
                dst[2] = v2;
            }
        }
        ApplyArgs::More(elements, count) => {
            super::copy_elements_to_regs(vm, elements, first, count);
        }
    }
}

/// The same for callers outside the loop. `limit` is `Heap::call_limit` in the loop, and the real
/// maximum after a safe point, which the loop may have left the call to.
#[inline(always)]
pub(crate) fn push_call(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    site: CallSite,
) -> Option<CallFrame> {
    if vm.frames.len() >= vm.top_frame()?.call_depth(limit) {
        return None;
    }
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, callee, index, chunk, marks)
        .or_else(|| find(vm, callee, index, chunk, marks, super::start::CALL_WAYS))?;
    push_target::<false, false>(vm, &target, Value::UNDEFINED, site)
}

#[inline(always)]
fn push_target<const ACTIVE: bool, const HAS_THIS: bool>(
    vm: &mut Vm,
    target: &Target,
    known_this: Value,
    site: CallSite,
) -> Option<CallFrame> {
    let base = site.caller_base + usize::from(site.a) + 1;
    if target.entry.has(Entry::CONVERTS_THIS) {
        if HAS_THIS {
            if !known_this.is_object() {
                if known_this.is_nullish() {
                    let slot = vm.regs.get_mut(base)?;
                    *slot = Value::from_object(vm.global_object?);
                } else {
                    return None;
                }
            }
        } else {
            let this = vm.regs.get_mut(base)?;
            if this.is_nullish() {
                *this = Value::from_object(vm.global_object?);
            } else if !this.is_object() {
                return None;
            }
        }
    }
    if let Some(caller) = vm.frames.last_mut() {
        if ACTIVE {
            let len = super::super::slot::active_upvals_len();
            caller.set_pc_with_upvals_len(site.resume_pc, len);
        } else {
            caller.set_pc(site.resume_pc);
        }
    }
    const ASYNC_SHIFT: u32 = Entry::ASYNC_SYNC.trailing_zeros() - FRAME_IS_ASYNC.trailing_zeros();
    let flags = ((target.entry.raw() >> ASYNC_SHIFT) as u16) & FRAME_IS_ASYNC;
    let place = Place {
        ret_dst: u16::from(site.a),
        flags,
        ..Place::new(base, usize::from(site.argc))
    };
    Some(push(vm, target, place))
}

#[inline(always)]
pub(super) fn push_known(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    index: u32,
    chunk: ChunkId,
    marks: u16,
    site: CallSite,
) -> Option<CallFrame> {
    if vm.frames.len() >= vm.top_frame()?.call_depth(limit) {
        return None;
    }
    let target = target_cached(vm, callee, index, chunk, marks)
        .or_else(|| find(vm, callee, index, chunk, marks, super::start::CALL_WAYS))?;
    push_target::<false, false>(vm, &target, Value::UNDEFINED, site)
}

#[cfg(test)]
#[path = "enter_tests.rs"]
mod tests;
