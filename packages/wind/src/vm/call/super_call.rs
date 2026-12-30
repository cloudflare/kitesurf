// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs parent constructors in the current interpreter loop. A nested loop for each `super()`
//! costs more than most constructors do, and it uses up the native stack.

use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::builtins::function::FLAG_BOUND;
use crate::compiler::bytecode::{Entry, ExtOp};
use crate::heap::{FLAG_CTOR, FLAG_DYNAMIC_CTOR, ObjectKind, SlabClass};
use crate::value::{ChunkId, ObjectId, Value};

use super::super::Vm;
use super::super::dispatch_cold::Resume;
use super::super::frame::{
    CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_SAMPLED, FRAME_IS_SUPER,
    MAX_CALL_DEPTH, NO_RESULT,
};
use super::super::instance_of::{
    CTOR_FLAT_BIT, CTOR_KIND_ARRAY, CTOR_KIND_ERROR, CTOR_KIND_MAP, CTOR_KIND_NATIVE_BASE,
    CTOR_KIND_OBJECT, CTOR_KIND_SET, CTOR_MULTI_HOP_BIT, CTOR_TRIVIAL_BIT, cache_ctor_entry,
    cache_field_init_target, cached_ctor_slot, cached_field_init_target, constructor_prototype,
    constructor_prototype_with_header, ctor_cache_hops, ctor_cache_target, try_construct_flat_slot,
};
use super::leave::PackedResume;
use super::start::{Place, Target, closure_parts, find, find_plain, push, target_cached};
use super::{CallSite, instance, is_default_derived_ctor};

mod builtin;
mod bound;
mod derived;
mod field_init;
pub(super) use bound::construct_bound_slow;
pub(super) use derived::{DERIVED_CACHE_ENTRIES, DerivedCtorEntry, SuperCtorEntry, SuperFlatPlan};
pub(super) use field_init::{FIELD_INIT_PLAN_ENTRIES, FieldInitPlan, NEW_TARGET_CACHE_ENTRIES};
pub(in crate::vm::call) use builtin::alloc_class0_payload;
pub(in crate::vm::call) use builtin::construct_direct_error;
pub(crate) use builtin::construct_native_with_shim;

/// What a constructor starts with. Its arguments are still in the registers of the caller.
struct Start {
    parent: ObjectId,
    new_target: Value,
    first: usize,
    argc: usize,
    dest: u16,
    flags: u16,
    resume_pc: u32,
}

/// Result of attempting to push a parent constructor frame directly. A one-byte enum keeps
/// `JsError` off the shadow stack on every `super()` call.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SuperPush {
    Pushed = 0,
    Fallback = 1,
    OutOfFuel = 2,
}

enum PushOutcome {
    Pushed,
    Fallback,
    OutOfFuel,
}

enum Found {
    Target(Target, u16),
    Builtin(u8),
    None,
    OutOfFuel,
}

#[inline(always)]
fn ctor_ways(marks: u16) -> u64 {
    if marks & FLAG_CTOR != 0 {
        Entry::CONSTRUCTS | Entry::CONSTRUCTS_CLASS | Entry::CONSTRUCTS_DERIVED
    } else {
        Entry::CONSTRUCTS
    }
}

#[inline(always)]
fn callable_header(vm: &Vm, value: Value) -> Option<(ObjectId, [u64; 2], [u64; 2])> {
    let owner = value.as_object()?;
    let raw = owner.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(raw..raw + 2)? else {
        return None;
    };
    let kind = ((g1[1] >> 16) & 0xFF) as u8;
    if kind != ObjectKind::Closure as u8 && kind != ObjectKind::NativeFn as u8 {
        return None;
    }
    Some((owner, g0, g1))
}

#[inline(always)]
fn parent_may_be_builtin(vm: &Vm, g0: [u64; 2]) -> bool {
    let Some(parent) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        return false;
    };
    let Some(&[_, word3]) = vm.heap.cells.get(parent.raw() as usize + 1) else {
        return false;
    };
    let kind = ((word3 >> 16) & 0xFF) as u8;
    kind == ObjectKind::NativeFn as u8
        || (kind == ObjectKind::Closure as u8 && (word3 >> 32) as u32 == 1)
}

#[inline(always)]
fn array_len_arg(vm: &Vm, slot: usize) -> Option<u32> {
    vm.regs
        .get(slot)
        .and_then(|v| v.as_i32())
        .and_then(|n| u32::try_from(n).ok())
}

#[inline(always)]
fn store_reg(vm: &mut Vm, slot: usize, value: Value) {
    if let Some(register) = vm.regs.get_mut(slot) {
        *register = value;
    }
}

#[inline(always)]
fn set_caller_pc(vm: &mut Vm, resume_pc: u32) {
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
}

#[inline(always)]
fn new_target_cold(vm: &mut Vm, target: &Target, new_target: Value) -> Option<(u16, u16)> {
    if target.entry.has(Entry::NEEDS_NEW_TARGET) && new_target.as_object() != Some(target.closure) {
        let mut cold = CallFrameCold::new();
        cold.new_target = new_target;
        let cold_idx = vm.alloc_cold_frame(cold)?.raw();
        Some((FRAME_HAS_COLD, cold_idx))
    } else {
        Some((0, u16::MAX))
    }
}

#[inline(always)]
fn copy_ctor_args(vm: &mut Vm, base: usize, first: usize, argc: usize) {
    match argc {
        0 => {}
        1 => vm.regs[base + 1] = vm.regs[first],
        _ => vm.regs.copy_within(first..first + argc, base + 1),
    }
}

/// Pushes a constructor frame on the active VM slot in a single register return.
/// Non-slot VMs return `NONE` so `construct_ic` runs without duplicating hot helpers.
#[inline(always)]
pub(crate) fn push_construct_fast(
    vm: &mut Vm,
    callee: ObjectId,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> PackedResume {
    if core::ptr::eq(vm, super::super::slot::addr()) {
        let site = u64::from(a) | (u64::from(argc) << 8) | (u64::from(resume_pc) << 32);
        push_construct_fast_slot(vm, callee, site)
    } else {
        PackedResume::NONE
    }
}

#[inline(never)]
fn push_construct_fast_slot(vm: &mut Vm, callee: ObjectId, site: u64) -> PackedResume {
    if let Some((cache_slot, proto_bits, slot_class)) = cached_ctor_slot(vm, callee) {
        let tag = ((slot_class >> 24) & 0x7F) as u8;
        if tag >= CTOR_KIND_NATIVE_BASE {
            let hops = if slot_class & CTOR_MULTI_HOP_BIT == 0 {
                1
            } else {
                ctor_cache_hops(vm, cache_slot)
            };
            return builtin::finish_cached_builtin_ctor(vm, tag, proto_bits, site, hops);
        }
        let depth = vm.frames.len();
        let Some(caller) = vm.frames.last() else {
            return PackedResume::NONE;
        };
        if depth >= caller.call_depth(vm.heap.call_limit()) {
            return PackedResume::NONE;
        }
        let (a, argc, resume_pc) = (site as u8, (site >> 8) as u8, (site >> 32) as u32);
        let base = caller.reg_base() as usize + usize::from(a);
        let class = SlabClass::from_u8(tag).unwrap_or(SlabClass::Class4);
        let proto = Value(proto_bits).as_object();
        let target = if slot_class & (CTOR_FLAT_BIT | CTOR_TRIVIAL_BIT) == 0 {
            let Some((chunk, entry, body, code, upvals, upvals_len)) =
                ctor_cache_target(vm, cache_slot)
            else {
                return PackedResume::NONE;
            };
            if entry.has(Entry::NEEDS_NEW_TARGET)
                && field_init::is_trivial_new_target_ctor(vm, cache_slot, chunk)
            {
                None
            } else {
                Some((chunk, entry, body, code, upvals, upvals_len))
            }
        } else if slot_class & CTOR_FLAT_BIT != 0 {
            if let Some(inst) = try_construct_flat_slot(vm, cache_slot, class, proto, base, argc) {
                store_reg(vm, base, Value::from_object(inst));
                return PackedResume::same_frame(vm, base - usize::from(a), resume_pc);
            }
            match ctor_cache_target(vm, cache_slot) {
                Some(parts) => Some(parts),
                None => return PackedResume::NONE,
            }
        } else {
            None
        };
        #[cfg(not(feature = "gc_zeal"))]
        let inst = vm.heap.alloc_ordinary_empty_fast(class, proto);
        #[cfg(feature = "gc_zeal")]
        let inst = vm.alloc_ordinary_empty(class, proto);
        let Some((chunk, entry, body, code, upvals, upvals_len)) = target else {
            store_reg(vm, base, Value::from_object(inst));
            return PackedResume::same_frame(vm, base - usize::from(a), resume_pc);
        };
        store_reg(vm, base, Value::from_object(inst));
        #[cfg(not(feature = "gc_zeal"))]
        if vm.call_cache.has_init_only_ctors()
            && field_init::try_finish_init_only_ctor(vm, callee, Value::from_object(inst))
        {
            return PackedResume::same_frame(vm, base - usize::from(a), resume_pc);
        }
        if let Some(caller) = vm.frames.get_mut(depth - 1) {
            caller.set_pc_with_upvals_len(resume_pc, super::super::slot::active_upvals_len());
        }
        let target = Target {
            chunk,
            closure: callee,
            entry,
            body,
            code,
            upvals,
            upvals_len,
        };
        let place = Place {
            ret_dst: u16::from(a),
            flags: FRAME_IS_CONSTRUCT,
            ..Place::new(base, usize::from(argc))
        };
        let frame = push(vm, &target, place);
        return PackedResume::some(Resume::at_code(vm, &frame, code));
    }
    if vm.call_cache.has_derived_ctors() {
        let res = derived::push_derived_fast_slot(vm, callee, site);
        if res.is_some() {
            return res;
        }
    }
    push_construct_miss_slot(vm, callee, site)
}

#[cold]
#[inline(never)]
fn push_construct_miss_slot(vm: &mut Vm, callee: ObjectId, site: u64) -> PackedResume {
    let a = site as u8;
    let argc = (site >> 8) as u8;
    let resume_pc = (site >> 32) as u32;
    let raw = callee.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(raw..raw + 2) else {
        return PackedResume::NONE;
    };
    let word3 = g1[1];
    if (word3 >> 16) & 0xFF != ObjectKind::Closure as u64 {
        if Some(callee) == vm.intrinsics.promise.ctor
            && argc >= 1
            && vm.fuel > 1
            && vm.heap.call_limit() != 0
        {
            return builtin::push_construct_promise(vm, vm.heap.call_limit(), a, resume_pc);
        }
        if Some(callee) == vm.intrinsics.array_ctor && argc <= 1 {
            return construct_array_fast(vm, a, argc, resume_pc);
        }
        if (word3 >> 16) & 0xFF == ObjectKind::NativeFn as u64
            && let Some(code) = g1[0].checked_sub(crate::builtins::typed_array::view::TAG_TA)
            && code < 12
            && argc <= 1
            && vm.intrinsics.typed_array_ctors[code as usize] == Some(callee)
            && vm.fuel > 1
            && vm.heap.call_limit() != 0
        {
            return builtin::construct_typed_array_fast(vm, a, argc, resume_pc, code as u8);
        }
        if argc == 1
            && Some(callee) == vm.intrinsics.date_ctor
            && vm.fuel > 1
            && vm.heap.call_limit() != 0
        {
            return construct_date_arg_fast(vm, a, resume_pc);
        }
        if argc == 0 && vm.fuel > 1 && vm.heap.call_limit() != 0 {
            if Some(callee) == vm.intrinsics.map_ctor {
                return construct_collection_fast(
                    vm,
                    a,
                    resume_pc,
                    ObjectKind::Map,
                    vm.intrinsics.map_proto,
                );
            }
            if Some(callee) == vm.intrinsics.set_ctor {
                return construct_collection_fast(
                    vm,
                    a,
                    resume_pc,
                    ObjectKind::Set,
                    vm.intrinsics.set_proto,
                );
            }
        }
        return PackedResume::NONE;
    }
    let marks = word3 as u16;
    if marks & FLAG_NON_CONSTRUCTIBLE != 0 {
        return PackedResume::NONE;
    }
    if marks & FLAG_BOUND != 0 {
        return bound::push_construct_bound_slot(vm, callee, g1[0] as u32, marks, site);
    }
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let limit = vm.heap.call_limit();
    if vm.frames.len() >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let caller_base = caller.reg_base() as usize;
    let payload = g1[0];
    let index = payload as u32;
    let Some(chunk) = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new) else {
        return PackedResume::NONE;
    };
    let ways = ctor_ways(marks);
    let Some(target) = target_cached(vm, callee, index, chunk, marks) else {
        return PackedResume::NONE;
    };
    if !target.entry.has(ways) {
        if marks & FLAG_CTOR != 0
            && (word3 >> 32) as u32 == 1
            && is_default_derived_ctor(vm, callee, chunk)
        {
            if parent_may_be_builtin(vm, g0) {
                let res = builtin::construct_default_derived_fast(vm, callee, g0, g1, site);
                if res.is_some() {
                    return res;
                }
            }
            return derived::construct_default_derived_js_miss(vm, callee, g0, g1, site);
        }
        return PackedResume::NONE;
    }
    let (this, sampled) = if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        let sampled = match constructor_prototype_with_header(vm, callee, g0, g1) {
            Some(Some(proto_id)) => {
                let sampled = instance::sampled_flag(vm, proto_id);
                if sampled == 0 {
                    derived::cache_own_derived_entry(vm, callee, g0, g1, proto_id, target);
                }
                sampled
            }
            _ => FRAME_IS_SAMPLED,
        };
        (Value::EMPTY, sampled)
    } else {
        let Some(proto) = constructor_prototype_with_header(vm, callee, g0, g1) else {
            return PackedResume::NONE;
        };
        let (this, sampled, class) =
            instance::create_inline_with_class(vm, proto.or(vm.intrinsics.object_proto));
        if sampled == 0
            && let Some(proto_id) = proto
        {
            cache_ctor_entry(
                vm,
                callee,
                proto_id,
                class,
                target.chunk,
                target.entry,
                target.body,
                target.code,
                target.upvals,
                target.upvals_len,
            );
        }
        (this, sampled)
    };
    let base = caller_base + usize::from(a);
    store_reg(vm, base, this);
    set_caller_pc(vm, resume_pc);
    let place = Place {
        ret_dst: u16::from(a),
        flags: FRAME_IS_CONSTRUCT | sampled,
        ..Place::new(base, usize::from(argc))
    };
    let frame = push(vm, &target, place);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

/// Enters a plain non-derived JS constructor for `Reflect.construct` inside the current loop.
/// Bails out unchanged for custom `newTarget`, non-dense argument lists, or derived classes.
#[inline(never)]
pub(super) fn reflect_construct_packed(
    vm: &mut Vm,
    window: usize,
    site_bits: u64,
    first: Value,
    second: Value,
) -> u64 {
    let a = site_bits as u8;
    let argc = (site_bits >> 8) as u8;
    let resume_pc = (site_bits >> 32) as u32;
    if argc < 2 {
        return Value::EMPTY.to_bits();
    }
    if argc >= 3 && vm.regs.get(window + 4).copied() != Some(first) {
        return Value::EMPTY.to_bits();
    }
    let Some(callee) = first.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let Some(args) = super::enter::read_apply_args(vm, second) else {
        return Value::EMPTY.to_bits();
    };
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return Value::EMPTY.to_bits();
    };
    if depth >= caller.call_depth(vm.heap.call_limit()) {
        return Value::EMPTY.to_bits();
    }
    let (target, this, sampled) =
        if let Some((cache_slot, proto_bits, slot_class)) = cached_ctor_slot(vm, callee) {
            let tag = ((slot_class >> 24) & 0x7F) as u8;
            if tag >= CTOR_KIND_NATIVE_BASE {
                return Value::EMPTY.to_bits();
            }
            let class = SlabClass::from_u8(tag).unwrap_or(SlabClass::Class4);
            let proto = Value(proto_bits).as_object();
            #[cfg(not(feature = "gc_zeal"))]
            let inst = vm.heap.alloc_ordinary_empty_fast(class, proto);
            #[cfg(feature = "gc_zeal")]
            let inst = vm.alloc_ordinary_empty(class, proto);
            if slot_class & CTOR_TRIVIAL_BIT != 0 {
                return Value::from_object(inst).to_bits();
            }
            let Some((chunk, entry, body, code, upvals, upvals_len)) =
                ctor_cache_target(vm, cache_slot)
            else {
                return Value::EMPTY.to_bits();
            };
            let target = Target {
                chunk,
                closure: callee,
                entry,
                body,
                code,
                upvals,
                upvals_len,
            };
            (target, Value::from_object(inst), 0)
        } else if let Some(resolved) = reflect_construct_miss(vm, callee) {
            resolved
        } else {
            return Value::EMPTY.to_bits();
        };
    let base = window + 1;
    let count = args.len();
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
        caller.set_pc(resume_pc);
    }
    let place = Place {
        ret_dst: u16::from(a),
        flags: FRAME_IS_CONSTRUCT | sampled,
        ..Place::new(base, count)
    };
    push(vm, &target, place);
    vm.regs[base] = this;
    super::enter::write_apply_args(vm, base + 1, args);
    super::super::packed::Packed::from_call(super::super::CallOutcome::Pushed).to_bits()
}

#[cold]
#[inline(never)]
fn reflect_construct_miss(vm: &mut Vm, callee: ObjectId) -> Option<(Target, Value, u16)> {
    let raw = callee.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(raw..raw + 2)? else {
        return None;
    };
    let word3 = g1[1];
    if (word3 >> 16) & 0xFF != ObjectKind::Closure as u64 {
        return None;
    }
    let marks = word3 as u16;
    if marks & (FLAG_NON_CONSTRUCTIBLE | FLAG_BOUND) != 0 {
        return None;
    }
    let payload = g1[0];
    let index = payload as u32;
    let chunk = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new)?;
    let ways = if marks & FLAG_CTOR != 0 {
        Entry::CONSTRUCTS | Entry::CONSTRUCTS_CLASS
    } else {
        Entry::CONSTRUCTS
    };
    let target = target_cached(vm, callee, index, chunk, marks)?;
    if !target.entry.has(ways) || target.entry.has(Entry::ASYNC_SYNC) {
        return None;
    }
    let proto = constructor_prototype_with_header(vm, callee, g0, g1)?;
    let (this, sampled, class) =
        instance::create_inline_with_class(vm, proto.or(vm.intrinsics.object_proto));
    if sampled == 0
        && let Some(proto_id) = proto
    {
        cache_ctor_entry(
            vm,
            callee,
            proto_id,
            class,
            target.chunk,
            target.entry,
            target.body,
            target.code,
            target.upvals,
            target.upvals_len,
        );
    }
    Some((target, this, sampled))
}

#[inline(never)]
fn construct_array_fast(vm: &mut Vm, a: u8, argc: u8, resume_pc: u32) -> PackedResume {
    if vm.heap.call_limit() == 0 {
        return PackedResume::NONE;
    }
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let caller_base = caller.reg_base() as usize;
    let slot = caller_base + usize::from(a);
    let len = if argc == 0 {
        0u32
    } else {
        let Some(len) = array_len_arg(vm, slot + 1) else {
            return PackedResume::NONE;
        };
        len
    };
    let Ok(value) = crate::builtins::array_with_len_proto(vm, len, vm.intrinsics.array_proto)
    else {
        return PackedResume::NONE;
    };
    store_reg(vm, slot, value);
    PackedResume::same_frame(vm, caller_base, resume_pc)
}

#[inline(never)]
fn construct_collection_fast(
    vm: &mut Vm,
    a: u8,
    resume_pc: u32,
    kind: ObjectKind,
    proto: Option<ObjectId>,
) -> PackedResume {
    let Some(proto) = proto else {
        return PackedResume::NONE;
    };
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let caller_base = caller.reg_base() as usize;
    let slot = caller_base + usize::from(a);
    let mut header = crate::heap::ObjHeader::new(kind);
    header.proto = Some(proto);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    store_reg(vm, slot, Value::from_object(id));
    PackedResume::same_frame(vm, caller_base, resume_pc)
}

/// Constructs `new Date(ms | date | undefined | cached-str)` inside the interpreter loop.
/// Uncached strings and non-Date objects fall back to `date_ctor` for parsing and `ToPrimitive`.
#[inline(never)]
fn construct_date_arg_fast(vm: &mut Vm, a: u8, resume_pc: u32) -> PackedResume {
    let Some(proto) = vm.intrinsics.date_proto else {
        return PackedResume::NONE;
    };
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let caller_base = caller.reg_base() as usize;
    let slot = caller_base + usize::from(a);
    let Some(&arg0) = vm.regs.get(slot + 1) else {
        return PackedResume::NONE;
    };
    let time_bits = if let Some(int) = arg0.as_i32() {
        f64::from(int).to_bits()
    } else if arg0.is_f64() {
        crate::builtins::date_math::time_clip(arg0.as_f64_unchecked()).to_bits()
    } else if arg0.is_undefined() {
        f64::NAN.to_bits()
    } else if let Some(id) = arg0.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Date
    {
        vm.heap.header(id).payload
    } else if let Some(id) = arg0.as_string() {
        let Some(bits) = vm.date_cache.get_parsed(id, vm.heap.gc_count() as u32) else {
            return PackedResume::NONE;
        };
        bits
    } else {
        return PackedResume::NONE;
    };
    let id = crate::builtins::date::alloc_date_object(vm, proto, time_bits);
    store_reg(vm, slot, Value::from_object(id));
    PackedResume::same_frame(vm, caller_base, resume_pc)
}

/// Pushes a constructor frame after the slow path checked safe points with `limit`.
/// `None` leaves everything as it was so the general constructor path can run.
#[inline(always)]
pub(super) fn push_construct(
    vm: &mut Vm,
    limit: usize,
    callee: ObjectId,
    site: CallSite,
) -> Option<Resume> {
    if vm.frames.len() >= vm.frames.last()?.call_depth(limit) {
        return None;
    }
    if Some(callee) == vm.intrinsics.promise.ctor && site.argc >= 1 {
        return builtin::push_construct_promise(vm, limit, site.a, site.resume_pc).into_option();
    }
    push_construct_checked(vm, callee, site)
}

#[inline(always)]
fn push_construct_checked(vm: &mut Vm, callee: ObjectId, site: CallSite) -> Option<Resume> {
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & FLAG_NON_CONSTRUCTIBLE != 0 {
        return None;
    }
    let ways = ctor_ways(marks);
    let target = match target_cached(vm, callee, index, chunk, marks) {
        Some(target) if target.entry.has(ways) => target,
        Some(_) => return None,
        None => find(vm, callee, index, chunk, marks, ways)?,
    };
    let (this, sampled) = if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        let sampled = match constructor_prototype(vm, callee) {
            Some(Some(proto)) => instance::sampled_flag(vm, proto),
            _ => FRAME_IS_SAMPLED,
        };
        (Value::EMPTY, sampled)
    } else {
        let proto = constructor_prototype(vm, callee)?.or(vm.intrinsics.object_proto);
        instance::create(vm, proto)
    };
    let base = site.window();
    store_reg(vm, base, this);
    set_caller_pc(vm, site.resume_pc);
    let place = Place {
        ret_dst: u16::from(site.a),
        flags: FRAME_IS_CONSTRUCT | sampled,
        ..Place::new(base, usize::from(site.argc))
    };
    let frame = push(vm, &target, place);
    Some(Resume::at_code(vm, &frame, target.code))
}

/// Reports whether an `Ext` opcode may push a callee frame directly inside `run_u32`.
/// One bitmask test keeps `run_u32` unchanged while routing spread calls out of `exec_ext`.
#[inline(always)]
pub(crate) fn pushes_ext_frame(op: u8) -> bool {
    const MASK: u64 = (1 << ExtOp::SuperConstruct as u32)
        | (1 << ExtOp::InitFields as u32)
        | (1 << ExtOp::CallSpread as u32)
        | (1 << ExtOp::ConstructSpread as u32);
    op < 64 && (MASK >> op) & 1 != 0
}

/// Enters `SuperConstruct`, `InitFields`, or spread calls on the active VM slot.
/// Returning `NONE` leaves state untouched so `ext::cold_step` takes over.
#[inline(always)]
pub(crate) fn push_class_ext_resume(
    vm: &mut Vm,
    op_byte: u8,
    word: u32,
    payload: u32,
    instr_pc: u32,
) -> PackedResume {
    if core::ptr::eq(vm, super::super::slot::addr()) {
        push_class_ext_resume_slot(vm, op_byte, word, payload, instr_pc)
    } else {
        PackedResume::NONE
    }
}

#[inline(never)]
fn push_class_ext_resume_slot(
    vm: &mut Vm,
    op_byte: u8,
    word: u32,
    payload: u32,
    instr_pc: u32,
) -> PackedResume {
    if op_byte == ExtOp::SuperConstruct as u8 {
        if (payload >> 16) as u8 == 1 {
            return PackedResume::NONE;
        }
        return push_super_fast(vm, word, payload, instr_pc + 2);
    }
    if op_byte == ExtOp::InitFields as u8 {
        return push_field_init_resume(vm, instr_pc);
    }
    super::spread::push_spread_resume(
        vm,
        op_byte == ExtOp::ConstructSpread as u8,
        word,
        payload,
        instr_pc,
    )
    .map_or(PackedResume::NONE, PackedResume::some)
}

#[inline(always)]
fn push_super_fast(vm: &mut Vm, word: u32, payload: u32, resume_pc: u32) -> PackedResume {
    let Some(frame) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let (base, flags, closure, frame_argc, cold_idx) = (
        frame.reg_base() as usize,
        frame.flags(),
        frame.closure(),
        frame.argc(),
        frame.cold_idx(),
    );
    let started = vm.regs.get(base).is_none_or(|this| this.is_object());
    if started || flags & FRAME_IS_CONSTRUCT == 0 {
        return PackedResume::NONE;
    }
    let new_target = if flags & FRAME_HAS_COLD == 0 {
        Value::from_object(closure)
    } else {
        vm.cold_frames
            .get(cold_idx as usize)
            .map(|cold| cold.new_target)
            .filter(|value| !value.is_undefined())
            .unwrap_or_else(|| Value::from_object(closure))
    };
    let raw = closure.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(raw..raw + 2) else {
        return PackedResume::NONE;
    };
    let Some(parent) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        return PackedResume::NONE;
    };
    let arg_base = payload as u8;
    let argc = usize::from((payload >> 8) as u8);
    let (first, argc) = if (g1[1] >> 32) as u32 == 1 && argc == 0 {
        (base + 1, usize::from(frame_argc))
    } else {
        (base + usize::from(arg_base), argc)
    };
    let dest = u16::from((word >> 16) as u8);
    if flags & FRAME_HAS_COLD == 0 && vm.call_cache.has_super_ctors() {
        let res = derived::push_super_cached(vm, closure, g0, base, dest, first, argc, resume_pc);
        if res.is_some() {
            return res;
        }
    }
    let (target, hops) = if let Some((cache_slot, _, slot_class)) = cached_ctor_slot(vm, parent)
        && (((slot_class >> 24) & 0x7F) as u8) < CTOR_KIND_NATIVE_BASE
        && let Some((chunk, entry, body, code, upvals, upvals_len)) =
            ctor_cache_target(vm, cache_slot)
    {
        (
            Target {
                chunk,
                closure: parent,
                entry,
                body,
                code,
                upvals,
                upvals_len,
            },
            0u16,
        )
    } else {
        match working_constructor(vm, parent) {
            Found::Target(target, hops) => (target, hops),
            Found::Builtin(tag) => {
                return finish_super_native(
                    vm, tag, new_target, base, dest, first, argc, resume_pc,
                );
            }
            Found::None | Found::OutOfFuel => return PackedResume::NONE,
        }
    };
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return PackedResume::NONE;
    }
    let (this, sampled, proto_for_cache, class_for_cache) =
        if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
            let proto = if new_target.as_object() == Some(closure) {
                constructor_prototype_with_header(vm, closure, g0, g1).flatten()
            } else if let Some((owner, og0, og1)) = callable_header(vm, new_target) {
                constructor_prototype_with_header(vm, owner, og0, og1).flatten()
            } else {
                None
            };
            let sampled = proto.map_or(FRAME_IS_SAMPLED, |p| instance::sampled_flag(vm, p));
            (Value::EMPTY, sampled, proto, SlabClass::Class4)
        } else {
            let Some(owner) = new_target.as_object() else {
                return PackedResume::NONE;
            };
            let (og0, og1) = if owner == closure {
                (g0, g1)
            } else {
                let Some((_, og0, og1)) = callable_header(vm, new_target) else {
                    return PackedResume::NONE;
                };
                (og0, og1)
            };
            let Some(proto) = constructor_prototype_with_header(vm, owner, og0, og1).flatten()
            else {
                return PackedResume::NONE;
            };
            let (this, sampled, class) = instance::create_inline_with_class(vm, Some(proto));
            (this, sampled, Some(proto), class)
        };
    if flags & FRAME_HAS_COLD == 0
        && sampled == 0
        && let Some(proto_id) = proto_for_cache
    {
        derived::cache_super_entry(
            vm,
            closure,
            g0,
            g1,
            parent,
            proto_id,
            class_for_cache,
            hops,
            target,
        );
    }
    let Some((cold_flag, cold_idx)) = new_target_cold(vm, &target, new_target) else {
        return PackedResume::NONE;
    };
    set_caller_pc(vm, resume_pc);
    let top = vm.register_top();
    let place = Place {
        ret_dst: dest,
        flags: FRAME_IS_CONSTRUCT | cold_flag | sampled | FRAME_IS_SUPER,
        cold_idx,
        ..Place::new(top, argc)
    };
    let frame = push(vm, &target, place);
    vm.regs[top] = this;
    copy_ctor_args(vm, top, first, argc);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

/// Completes `super(...)` targeting an intrinsic built-in without building a
/// temporary `new_target_context` dictionary or leaving `run_u32`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn finish_super_native(
    vm: &mut Vm,
    tag: u8,
    new_target: Value,
    base: usize,
    dest: u16,
    first: usize,
    argc: usize,
    resume_pc: u32,
) -> PackedResume {
    let Some((owner, g0, g1)) = callable_header(vm, new_target) else {
        return PackedResume::NONE;
    };
    if tag == CTOR_KIND_OBJECT && Some(owner) == vm.intrinsics.object_ctor {
        return PackedResume::NONE;
    }
    let Some(resolved) = constructor_prototype_with_header(vm, owner, g0, g1) else {
        return PackedResume::NONE;
    };
    let proto = resolved.or_else(|| builtin::builtin_fallback_proto(vm, tag));
    let Some(value) = builtin::construct_builtin_in_loop(vm, tag, proto, first, argc, resume_pc)
    else {
        return PackedResume::NONE;
    };
    store_reg(vm, base, value);
    store_reg(vm, base + usize::from(dest), value);
    PackedResume::same_frame(vm, base, resume_pc)
}

/// Checks whether `new_target`'s prototype still needs constructor samples without bailing
/// out of the fast path if reading `prototype` could be observable.
#[inline(always)]
fn derived_sampled_flag(vm: &mut Vm, new_target: Value) -> u16 {
    let Some(owner) = new_target.as_object() else {
        return FRAME_IS_SAMPLED;
    };
    if !matches!(
        vm.heap.kind_of(owner),
        ObjectKind::Closure | ObjectKind::NativeFn
    ) {
        return FRAME_IS_SAMPLED;
    }
    match constructor_prototype(vm, owner) {
        Some(Some(proto)) => instance::sampled_flag(vm, proto),
        _ => FRAME_IS_SAMPLED,
    }
}

#[inline(always)]
fn push_field_init_resume(vm: &mut Vm, instr_pc: u32) -> PackedResume {
    let depth = vm.frames.len();
    if depth >= MAX_CALL_DEPTH {
        return PackedResume::NONE;
    }
    let Some(frame) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let (closure, reg_base, base) = (
        frame.closure(),
        frame.reg_base() as usize,
        frame.reg_end() as usize,
    );
    let Some(&object) = vm.regs.get(reg_base) else {
        return PackedResume::NONE;
    };
    let probe = field_init::probe_field_init_fast(vm, closure, reg_base, instr_pc, object);
    if let field_init::FieldInitProbe::Done(resume) = probe {
        return resume;
    }
    let Some(target) =
        cached_field_init_target(vm, closure).or_else(|| resolve_field_init_target(vm, closure))
    else {
        return PackedResume::NONE;
    };
    if probe == field_init::FieldInitProbe::Miss {
        let resume =
            field_init::advance_field_init_plan(vm, closure, target, reg_base, instr_pc, object);
        if resume.is_some() {
            return resume;
        }
    }
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
        caller.set_pc_with_upvals_len(instr_pc + 2, super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: NO_RESULT,
        ..Place::new(base, 0)
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = object;
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

/// Resolves a class constructor's hidden field initializer and caches its `Target` once the
/// chunk is resident and non-lazy; `find_plain` rejects `Entry::ASYNC_SYNC` and bound/ctors.
#[cold]
#[inline(never)]
fn resolve_field_init_target(vm: &mut Vm, constructor: ObjectId) -> Option<Target> {
    let init = super::super::super_construct::field_init(vm, constructor)?;
    let callee = init.as_object()?;
    let target = find_plain(vm, callee)?;
    if vm
        .chunks
        .get(target.chunk)
        .and_then(|chunk| chunk.as_resident())
        .is_some_and(|body| body.lazy_id().is_none())
    {
        cache_field_init_target(vm, constructor, target);
    }
    Some(target)
}

/// Starts `new` on a class without a constructor of its own.
pub(super) fn push_inherited(vm: &mut Vm, callee: ObjectId, site: CallSite) -> SuperPush {
    let Some(parent) = vm.heap.header(callee).proto else {
        return SuperPush::Fallback;
    };
    let start = Start {
        parent,
        new_target: Value::from_object(callee),
        first: site.caller_base + usize::from(site.a) + 1,
        argc: usize::from(site.argc),
        dest: u16::from(site.a),
        flags: 0,
        resume_pc: site.resume_pc,
    };
    match push_constructor(vm, start) {
        PushOutcome::Pushed => SuperPush::Pushed,
        PushOutcome::Fallback => SuperPush::Fallback,
        PushOutcome::OutOfFuel => SuperPush::OutOfFuel,
    }
}

/// Finds the first constructor that does more than pass its arguments on, probing the call
/// cache first to skip repeated header, closure, and chunk-arena lookups.
#[inline(always)]
fn working_constructor(vm: &mut Vm, mut callee: ObjectId) -> Found {
    let mut hops = 0u16;
    loop {
        let Some((index, chunk, marks)) = closure_parts(vm, callee) else {
            if Some(callee) == vm.intrinsics.array_ctor {
                return Found::Builtin(CTOR_KIND_ARRAY);
            }
            if Some(callee) == vm.intrinsics.map_ctor {
                return Found::Builtin(CTOR_KIND_MAP);
            }
            if Some(callee) == vm.intrinsics.set_ctor {
                return Found::Builtin(CTOR_KIND_SET);
            }
            if Some(callee) == vm.intrinsics.error_ctor {
                return Found::Builtin(CTOR_KIND_ERROR);
            }
            if Some(callee) == vm.intrinsics.object_ctor {
                return Found::Builtin(CTOR_KIND_OBJECT);
            }
            return Found::None;
        };
        if marks & (FLAG_DYNAMIC_CTOR | FLAG_NON_CONSTRUCTIBLE | FLAG_BOUND) != 0 {
            return Found::None;
        }
        let ways = ctor_ways(marks);
        if let Some(target) = target_cached(vm, callee, index, chunk, marks)
            && target.entry.has(ways)
        {
            return Found::Target(target, hops);
        }
        if marks & FLAG_CTOR == 0 || !is_default_derived_ctor(vm, callee, chunk) {
            return match find(vm, callee, index, chunk, marks, ways) {
                Some(target) => Found::Target(target, hops),
                None => Found::None,
            };
        }
        if vm.fuel != u64::MAX && charge_ctor_hop(vm) {
            return Found::OutOfFuel;
        }
        let Some(parent) = vm.heap.proto_of(callee) else {
            return Found::None;
        };
        let Some(next_hops) = hops.checked_add(1) else {
            return Found::None;
        };
        hops = next_hops;
        callee = parent;
    }
}

/// Charges fuel for default derived constructor hops out of line so `push_constructor`
/// stays small enough to inline instance creation on the hot `super()` path.
#[cold]
#[inline(never)]
fn charge_ctor_hop(vm: &mut Vm) -> bool {
    vm.charge_work(1).is_err()
}

#[cold]
#[inline(never)]
fn push_constructor(vm: &mut Vm, start: Start) -> PushOutcome {
    let target = match working_constructor(vm, start.parent) {
        Found::Target(target, _) => target,
        Found::None | Found::Builtin(_) => return PushOutcome::Fallback,
        Found::OutOfFuel => return PushOutcome::OutOfFuel,
    };
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return PushOutcome::Fallback;
    }
    let (this, sampled) = if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        (Value::EMPTY, derived_sampled_flag(vm, start.new_target))
    } else {
        let Some((owner, og0, og1)) = callable_header(vm, start.new_target) else {
            return PushOutcome::Fallback;
        };
        let Some(proto) = constructor_prototype_with_header(vm, owner, og0, og1).flatten() else {
            return PushOutcome::Fallback;
        };
        instance::create(vm, Some(proto))
    };
    let Some((cold_flag, cold_idx)) = new_target_cold(vm, &target, start.new_target) else {
        return PushOutcome::Fallback;
    };
    set_caller_pc(vm, start.resume_pc);
    let base = vm.register_top();
    let place = Place {
        ret_dst: start.dest,
        flags: FRAME_IS_CONSTRUCT | cold_flag | sampled | start.flags,
        cold_idx,
        ..Place::new(base, start.argc)
    };
    let frame = push(vm, &target, place);
    store_reg(vm, base, this);
    copy_ctor_args(vm, base, start.first, start.argc);
    let _ = Resume::at_code(vm, &frame, target.code);
    PushOutcome::Pushed
}
#[cfg(test)]
mod tests;
