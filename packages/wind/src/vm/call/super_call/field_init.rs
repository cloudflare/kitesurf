// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frame-free execution for simple class field initializers (constants, parameterless closures,
//! and simple `this` reads), skipping the hidden initializer frame and open upvalues on hits.

use crate::atom::Atom;
use crate::compiler::bytecode::decode::jump_target;
#[cfg(not(feature = "gc_zeal"))]
use crate::compiler::bytecode::ChunkStorage;
use crate::compiler::bytecode::{
    ChunkFlags, DEFINE_OWN, ExtOp, JUMP_WHEN_TRUE, Opcode, PRIM_NULLISH, PRIM_STRICT_NULLISH,
    PrimKind, RETURN_UNDEFINED, Reg1Bx, Reg1BxReg, Reg1Sbx, Reg2Ic, ReturnOperands, decode_a,
    decode_b, decode_bx, decode_c, decode_op,
};
use crate::heap::{FLAG_CLEAN, FLAG_EXTENSIBLE, ObjectKind, UpvalueCell};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use super::super::super::Vm;
use super::super::leave::PackedResume;
#[cfg(not(feature = "gc_zeal"))]
use super::super::start::closure_parts;
use super::super::start::{Target, closure_payload};
pub(in crate::vm::call) const FIELD_INIT_PLAN_ENTRIES: usize = 64;
pub(in crate::vm::call) const NEW_TARGET_CACHE_ENTRIES: usize = 64;
const MAX_FIELD_INIT: usize = 8;
const MAX_TRACKED_REGS: usize = 32;
const STATE_EMPTY: u8 = 0;
const STATE_WARMING: u8 = 1;
const STATE_PLAN: u8 = 2;
const STATE_REJECTED: u8 = 3;
#[cfg(not(feature = "gc_zeal"))]
const CHILD_REJECT: u16 = ChunkFlags::GENERATOR
    | ChunkFlags::ASYNC
    | ChunkFlags::CONSTRUCTOR
    | ChunkFlags::DERIVED_CTOR
    | ChunkFlags::BOUND;
#[derive(Clone, Copy)]
enum FieldInitVal {
    None,
    Const(u64),
    ConstIdx(u16),
    This,
    StartProp(u8),
    EarlierField(u8),
    Closure { chunk: ChunkId, capture_this: bool },
}
/// Cached frame-free plan for one class constructor's `\0ks_fields` initializer chunk.
/// Guarded by constructor id, code eviction epoch, and GC count; cleared with `CallCache`.
#[derive(Clone, Copy)]
pub(in crate::vm::call) struct FieldInitPlan {
    constructor_raw: u32,
    code_epoch: u32,
    gc_count: u64,
    state: u8,
    init_only_ctor: bool,
    count: u8,
    base_offset: u8,
    init_chunk: Option<ChunkId>,
    start_shape: ShapeId,
    end_shape: ShapeId,
    fields: [FieldInitVal; MAX_FIELD_INIT],
}
impl FieldInitPlan {
    pub(in crate::vm::call) const EMPTY: Self = Self {
        constructor_raw: 0,
        code_epoch: u32::MAX,
        gc_count: u64::MAX,
        state: STATE_EMPTY,
        init_only_ctor: false,
        count: 0,
        base_offset: 0,
        init_chunk: None,
        start_shape: ShapeId::EMPTY,
        end_shape: ShapeId::EMPTY,
        fields: [FieldInitVal::None; MAX_FIELD_INIT],
    };
}
/// Classification of the cached plan slot before resolving the hidden initializer target.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FieldInitProbe {
    Done(PackedResume),
    Rejected,
    Miss,
}
#[inline(always)]
fn plan_slot(id: ObjectId) -> usize {
    (id.raw().wrapping_mul(0x9E37_79B1) >> 26) as usize
}
/// Runs a cached frame-free field plan before probing `field_init_targets`.
/// Returns `Rejected` for non-qualifying constructors so steady calls skip re-analysis.
#[inline(always)]
pub(super) fn probe_field_init_fast(
    vm: &mut Vm,
    constructor: ObjectId,
    reg_base: usize,
    instr_pc: u32,
    object: Value,
) -> FieldInitProbe {
    #[cfg(feature = "gc_zeal")]
    {
        let _ = (vm, constructor, reg_base, instr_pc, object);
        FieldInitProbe::Rejected
    }
    #[cfg(not(feature = "gc_zeal"))]
    {
        let Some(table) = vm.call_cache.field_init_plans() else {
            return FieldInitProbe::Miss;
        };
        let slot = plan_slot(constructor);
        let entry = &table[slot];
        if entry.constructor_raw != constructor.raw()
            || entry.code_epoch != vm.chunks.evictions()
            || entry.gc_count != vm.heap.gc_count()
        {
            return FieldInitProbe::Miss;
        }
        if entry.state == STATE_PLAN {
            if execute_field_init_plan(vm, slot, object) {
                return FieldInitProbe::Done(PackedResume::same_frame(vm, reg_base, instr_pc + 2));
            }
            return FieldInitProbe::Rejected;
        }
        if entry.state == STATE_REJECTED {
            return FieldInitProbe::Rejected;
        }
        FieldInitProbe::Miss
    }
}
/// Advances a constructor from unseen -> warming (first call) -> analyzed plan (second call).
/// Waiting one call lets the real initializer create shape transitions and closure names first.
#[cold]
#[inline(never)]
pub(super) fn advance_field_init_plan(
    vm: &mut Vm,
    constructor: ObjectId,
    target: Target,
    reg_base: usize,
    instr_pc: u32,
    object: Value,
) -> PackedResume {
    #[cfg(feature = "gc_zeal")]
    {
        let _ = (vm, constructor, target, reg_base, instr_pc, object);
        PackedResume::NONE
    }
    #[cfg(not(feature = "gc_zeal"))]
    {
        let evictions = vm.chunks.evictions();
        if evictions == u32::MAX {
            return PackedResume::NONE;
        }
        let gc_count = vm.heap.gc_count();
        let slot = plan_slot(constructor);
        let is_warming = vm.call_cache.field_init_plans().is_some_and(|table| {
            let entry = &table[slot];
            entry.state == STATE_WARMING
                && entry.constructor_raw == constructor.raw()
                && entry.code_epoch == evictions
                && entry.gc_count == gc_count
        });
        if !is_warming {
            let table = vm.call_cache.field_init_plans_mut();
            table[slot] = FieldInitPlan {
                constructor_raw: constructor.raw(),
                code_epoch: evictions,
                gc_count,
                state: STATE_WARMING,
                ..FieldInitPlan::EMPTY
            };
            return PackedResume::NONE;
        }
        let mut lazy_pending = false;
        if let Some(plan) =
            analyze_field_init_plan(vm, constructor, target, object, &mut lazy_pending)
        {
            let init_only = plan.init_only_ctor;
            let table = vm.call_cache.field_init_plans_mut();
            table[slot] = plan;
            if init_only {
                vm.call_cache.note_init_only_ctor();
            }
            if execute_field_init_plan(vm, slot, object) {
                return PackedResume::same_frame(vm, reg_base, instr_pc + 2);
            }
            return PackedResume::NONE;
        }
        if lazy_pending {
            return PackedResume::NONE;
        }
        let table = vm.call_cache.field_init_plans_mut();
        table[slot] = FieldInitPlan {
            constructor_raw: constructor.raw(),
            code_epoch: evictions,
            gc_count,
            state: STATE_REJECTED,
            ..FieldInitPlan::EMPTY
        };
        PackedResume::NONE
    }
}
#[cfg(not(feature = "gc_zeal"))]
#[inline(never)]
fn execute_field_init_plan(vm: &mut Vm, slot: usize, object: Value) -> bool {
    let Some(id) = object.as_object() else {
        return false;
    };
    let Some((w0, _, w3)) = vm.heap.array_header_words(id) else {
        return false;
    };
    let (start_shape, end_shape, count, base_offset, init_chunk) = {
        let Some(table) = vm.call_cache.field_init_plans() else {
            return false;
        };
        let plan = &table[slot];
        (
            plan.start_shape,
            plan.end_shape,
            usize::from(plan.count),
            usize::from(plan.base_offset),
            plan.init_chunk,
        )
    };
    let plain = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Ordinary.as_u8()) << 16);
    let mask = u64::from(!FLAG_CLEAN) | (0xFF << 16);
    if (w3 & mask) != plain || ShapeId(w0 as u32) != start_shape {
        return false;
    }
    let cap = ((w3 >> 24) & 0xFF) as usize;
    if base_offset + count > cap {
        return false;
    }
    let mut vals = [Value::UNDEFINED; MAX_FIELD_INIT];
    for idx in 0..count {
        let Some(field) = vm
            .call_cache
            .field_init_plans()
            .map(|t| t[slot].fields[idx])
        else {
            return false;
        };
        vals[idx] = match field {
            FieldInitVal::Const(bits) => Value(bits),
            FieldInitVal::ConstIdx(const_idx) => {
                let Some(init_chunk) = init_chunk else {
                    return false;
                };
                let Some(body) = vm.chunks.get(init_chunk).and_then(|c| c.as_resident()) else {
                    return false;
                };
                let Some(&val) = body.consts.get(usize::from(const_idx)) else {
                    return false;
                };
                val
            }
            FieldInitVal::This => object,
            FieldInitVal::StartProp(src_offset) => vm.heap.inline_value(id, src_offset),
            FieldInitVal::EarlierField(pos) => vals[usize::from(pos)],
            FieldInitVal::Closure {
                chunk,
                capture_this,
            } => {
                #[cfg(test)]
                crate::counters::count(crate::counters::Event::Closure);
                let proto = vm.intrinsics.function_proto;
                let (payload, inline_upvals) = if capture_this {
                    let upval = vm.heap.alloc_upvalue(UpvalueCell::closed(object));
                    let list = vm.heap.upval_lists.alloc_one(upval);
                    (closure_payload(list.raw(), Some(chunk)), true)
                } else {
                    (closure_payload(0, Some(chunk)), false)
                };
                let Some(closure) = vm.heap.alloc_closure_cell(proto, payload, inline_upvals)
                else {
                    return false;
                };
                Value::from_object(closure)
            }
            FieldInitVal::None => return false,
        };
    }
    vm.heap.set_shape(id, end_shape);
    for (idx, &value) in vals[..count].iter().enumerate() {
        vm.heap
            .set_inline_value(id, (base_offset + idx) as u8, value);
    }
    true
}
// Recognizes empty base constructors whose body is `InitFields` followed by returning
// `undefined`, so `push_construct_fast_slot` can run the field plan without a frame.
#[cfg(not(feature = "gc_zeal"))]
fn is_init_only_base_ctor(vm: &Vm, constructor: ObjectId) -> bool {
    let Some((_, ctor_chunk, _)) = closure_parts(vm, constructor) else {
        return false;
    };
    let Some(body) = vm.chunks.get(ctor_chunk).and_then(|c| c.as_resident()) else {
        return false;
    };
    let reject = ChunkFlags::DERIVED_CTOR
        | ChunkFlags::HAS_DYNAMIC_ENV
        | ChunkFlags::NEEDS_ARGUMENTS
        | ChunkFlags::SCAN_NEW_TARGET
        | ChunkFlags::SCAN_EXTRA_ARGS
        | ChunkFlags::GENERATOR
        | ChunkFlags::ASYNC
        | ChunkFlags::ARROW;
    if !body.flags.has(ChunkFlags::CONSTRUCTOR)
        || body.flags.0 & reject != 0
        || body.lazy_id().is_some()
        || body.param_count != 0
        || !body.handlers().is_empty()
    {
        return false;
    }
    let code = &body.code;
    if code.len() < 3
        || decode_op(code[0]) != Opcode::Ext
        || decode_a(code[0]) != ExtOp::InitFields as u8
        || decode_bx(code[0]) != 0
        || code[1] != 0
    {
        return false;
    }
    if code.len() == 3 {
        let ret = ReturnOperands::decode(code[2]);
        return decode_op(code[2]) == Opcode::Return && ret.bx() == RETURN_UNDEFINED;
    }
    if code.len() == 4
        && decode_op(code[2]) == Opcode::LoadPrim
        && decode_bx(code[2]) == PrimKind::Undefined as u16
        && decode_op(code[3]) == Opcode::Return
    {
        let dst = decode_a(code[2]);
        let ret = ReturnOperands::decode(code[3]);
        return ret.bx() == 0 && ret.a() == dst;
    }
    false
}
/// Runs a cached frame-free field plan directly for empty base constructors with fields.
/// Outlined so `push_construct_fast_slot` keeps its hot non-field construction path lean.
#[cfg(not(feature = "gc_zeal"))]
#[inline(never)]
pub(super) fn try_finish_init_only_ctor(vm: &mut Vm, constructor: ObjectId, object: Value) -> bool {
    let Some(table) = vm.call_cache.field_init_plans() else {
        return false;
    };
    let slot = plan_slot(constructor);
    let entry = &table[slot];
    if entry.state != STATE_PLAN
        || !entry.init_only_ctor
        || entry.constructor_raw != constructor.raw()
        || entry.code_epoch != vm.chunks.evictions()
        || entry.gc_count != vm.heap.gc_count()
    {
        return false;
    }
    execute_field_init_plan(vm, slot, object)
}
const NT_STATE_TRIVIAL: u64 = 1 << 62;
const NT_STATE_NON_TRIVIAL: u64 = 2 << 62;
const NT_KEY_MASK: u64 = (1u64 << 62) - 1;
const NT_MAX_EVICTIONS: u32 = 1 << 30;
/// Reports whether a cached non-derived constructor with `NEEDS_NEW_TARGET` is a no-op under
/// `new`, memoized per `ctor_cache` slot and outlined to keep `push_construct_fast_slot` lean.
#[inline(never)]
pub(super) fn is_trivial_new_target_ctor(vm: &mut Vm, cache_slot: usize, chunk: ChunkId) -> bool {
    let evictions = vm.chunks.evictions();
    if evictions >= NT_MAX_EVICTIONS || cache_slot >= NEW_TARGET_CACHE_ENTRIES {
        return false;
    }
    let key = u64::from(chunk.0.get()) | (u64::from(evictions) << 32);
    if let Some(table) = vm.call_cache.new_target_trivial() {
        let stamped = table[cache_slot];
        if stamped & NT_KEY_MASK == key {
            return stamped & NT_STATE_TRIVIAL != 0;
        }
    }
    classify_new_target_ctor(vm, cache_slot, chunk, key)
}
#[cold]
#[inline(never)]
fn classify_new_target_ctor(vm: &mut Vm, cache_slot: usize, chunk: ChunkId, key: u64) -> bool {
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return false;
    };
    if body.lazy_id().is_some() {
        return false;
    }
    let trivial = analyze_trivial_new_target(body);
    let state = if trivial {
        NT_STATE_TRIVIAL
    } else {
        NT_STATE_NON_TRIVIAL
    };
    vm.call_cache.new_target_trivial_mut()[cache_slot] = key | state;
    trivial
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum NtVal {
    Unknown,
    NewTarget,
    Prim(u16),
    Bool(bool),
}
// Steps forward through a constructor knowing only that `new.target` is a truthy non-nullish
// closure under `new`, proving it reaches `return` without side effects or object overrides.
fn forward_jump(code: &[u32], pc: usize, word: u32) -> Option<usize> {
    let target = jump_target(code, pc, word)?;
    let next = usize::try_from(target).ok()?;
    (next > pc).then_some(next)
}
fn step_ext_nt(code: &[u32], pc: usize, word: u32, regs: &mut [NtVal; 16]) -> Option<usize> {
    let payload = *code.get(pc + 1)?;
    let op_byte = decode_a(word);
    if op_byte == ExtOp::GetNewTarget as u8 {
        let dst = usize::from(decode_bx(word) as u8);
        if dst == 0 || dst >= regs.len() {
            return None;
        }
        regs[dst] = NtVal::NewTarget;
        return Some(pc + 2);
    }
    if op_byte == ExtOp::StrictNotEq as u8 {
        let dst = usize::from(decode_bx(word) as u8);
        let left = usize::from(payload as u8);
        let right = usize::from((payload >> 8) as u8);
        if dst == 0 || dst >= regs.len() || left >= regs.len() || right >= regs.len() {
            return None;
        }
        match (regs[left], regs[right]) {
            (NtVal::NewTarget, NtVal::Prim(0..=3)) | (NtVal::Prim(0..=3), NtVal::NewTarget) => {
                regs[dst] = NtVal::Bool(true);
            }
            _ => return None,
        }
        return Some(pc + 2);
    }
    if op_byte == ExtOp::Eq as u8 || op_byte == ExtOp::NotEq as u8 {
        let dst = usize::from(decode_bx(word) as u8);
        let left = usize::from(payload as u8);
        let right = usize::from((payload >> 8) as u8);
        if dst == 0 || dst >= regs.len() || left >= regs.len() || right >= regs.len() {
            return None;
        }
        match (regs[left], regs[right]) {
            (NtVal::NewTarget, NtVal::Prim(0 | 1)) | (NtVal::Prim(0 | 1), NtVal::NewTarget) => {
                regs[dst] = NtVal::Bool(op_byte == ExtOp::NotEq as u8);
            }
            _ => return None,
        }
        return Some(pc + 2);
    }
    if op_byte == ExtOp::JmpIfNullish as u8 || op_byte == ExtOp::JmpIfNotNullish as u8 {
        let reg = usize::from(decode_bx(word) as u8);
        if reg >= regs.len() || regs[reg] != NtVal::NewTarget {
            return None;
        }
        if op_byte == ExtOp::JmpIfNotNullish as u8 {
            return forward_jump(code, pc, word);
        }
        return Some(pc + 2);
    }
    None
}
fn analyze_trivial_new_target(body: &crate::compiler::bytecode::ChunkBody) -> bool {
    let reject = ChunkFlags::DERIVED_CTOR
        | ChunkFlags::HAS_DYNAMIC_ENV
        | ChunkFlags::NEEDS_ARGUMENTS
        | ChunkFlags::SCAN_EXTRA_ARGS
        | ChunkFlags::GENERATOR
        | ChunkFlags::ASYNC
        | ChunkFlags::ARROW;
    if body.flags.0 & reject != 0 || body.lazy_id().is_some() {
        return false;
    }
    let code = &body.code;
    let mut regs = [NtVal::Unknown; 16];
    let mut pc = 0usize;
    for _ in 0..16 {
        let Some(&word) = code.get(pc) else {
            return false;
        };
        match decode_op(word) {
            Opcode::Mov => {
                let op = Reg1BxReg::decode(word);
                let (dst, src) = (usize::from(op.a()), usize::from(op.src()));
                if dst == 0 || dst >= regs.len() || src >= regs.len() {
                    return false;
                }
                regs[dst] = regs[src];
                pc += 1;
            }
            Opcode::LoadPrim => {
                let op = Reg1Bx::decode(word);
                let dst = usize::from(op.a());
                if dst == 0 || dst >= regs.len() || op.bx() > 3 {
                    return false;
                }
                regs[dst] = NtVal::Prim(op.bx());
                pc += 1;
            }
            Opcode::Not => {
                let op = Reg1BxReg::decode(word);
                let (dst, src) = (usize::from(op.a()), usize::from(op.src()));
                if dst == 0 || dst >= regs.len() || src >= regs.len() {
                    return false;
                }
                regs[dst] = match regs[src] {
                    NtVal::NewTarget | NtVal::Prim(3) => NtVal::Bool(false),
                    NtVal::Prim(0..=2) => NtVal::Bool(true),
                    NtVal::Bool(b) => NtVal::Bool(!b),
                    _ => return false,
                };
                pc += 1;
            }
            Opcode::StrictEq => {
                let dst = usize::from(decode_a(word));
                let left = usize::from(decode_b(word));
                let right = usize::from(decode_c(word));
                if dst == 0 || dst >= regs.len() || left >= regs.len() || right >= regs.len() {
                    return false;
                }
                match (regs[left], regs[right]) {
                    (NtVal::NewTarget, NtVal::Prim(0..=3))
                    | (NtVal::Prim(0..=3), NtVal::NewTarget) => {
                        regs[dst] = NtVal::Bool(false);
                    }
                    _ => return false,
                }
                pc += 1;
            }
            Opcode::CmpPrimJmp => {
                let reg = usize::from(decode_a(word));
                let prim = decode_bx(word);
                let Some(&payload) = code.get(pc + 1) else {
                    return false;
                };
                if reg >= regs.len()
                    || regs[reg] != NtVal::NewTarget
                    || !matches!(prim, 0..=3 | PRIM_NULLISH | PRIM_STRICT_NULLISH)
                {
                    return false;
                }
                if payload & JUMP_WHEN_TRUE != 0 {
                    pc += 2;
                    continue;
                }
                let Some(next) = forward_jump(code, pc, word) else {
                    return false;
                };
                pc = next;
            }
            Opcode::Jmp => {
                let Some(next) = forward_jump(code, pc, word) else {
                    return false;
                };
                pc = next;
            }
            Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                let reg = usize::from(decode_a(word));
                if reg >= regs.len() {
                    return false;
                }
                let truthy = match regs[reg] {
                    NtVal::NewTarget | NtVal::Prim(3) => true,
                    NtVal::Prim(0..=2) => false,
                    NtVal::Bool(b) => b,
                    _ => return false,
                };
                if truthy != (decode_op(word) == Opcode::JmpIfTrue) {
                    pc += 1;
                    continue;
                }
                let Some(next) = forward_jump(code, pc, word) else {
                    return false;
                };
                pc = next;
            }
            Opcode::Ext => {
                let Some(next) = step_ext_nt(code, pc, word, &mut regs) else {
                    return false;
                };
                pc = next;
            }
            Opcode::Return => {
                let op = ReturnOperands::decode(word);
                return op.bx() == RETURN_UNDEFINED
                    || (op.bx() == 0
                        && (op.a() == 0
                            || matches!(
                                regs.get(usize::from(op.a())),
                                Some(NtVal::Prim(_) | NtVal::Bool(_))
                            )));
            }
            _ => return false,
        }
    }
    false
}
// Rejects arrow closures that may observe `home` through `super`, direct `eval`, or nested
// closures so skipping `ClosureData` stays unobservable.
#[cfg(not(feature = "gc_zeal"))]
fn arrow_avoids_home(code: &[u32]) -> bool {
    let mut pc = 0usize;
    while pc < code.len() {
        let word = code[pc];
        let width = crate::compiler::bytecode::decode::instruction_words(word);
        if pc + width > code.len() {
            return false;
        }
        if decode_op(word) == Opcode::Ext {
            let op_byte = decode_a(word);
            if op_byte == ExtOp::GetSuperProp as u8
                || op_byte == ExtOp::GetSuperElem as u8
                || op_byte == ExtOp::SetSuperElem as u8
                || op_byte == ExtOp::GetSuperBase as u8
                || op_byte == ExtOp::SuperConstruct as u8
                || op_byte == ExtOp::CallDirectEval as u8
                || op_byte == ExtOp::NewClosure as u8
            {
                return false;
            }
        }
        pc += width;
    }
    true
}
#[cfg(not(feature = "gc_zeal"))]
enum ChildBody<'a> {
    Ready(&'a crate::compiler::bytecode::ChunkBody),
    Pending,
    Reject,
}
// Distinguishes lazy plain/arrow field closures from permanently disqualified kinds so
// deferred compilation keeps warming without leaving async/generator classes unrejected.
#[cfg(not(feature = "gc_zeal"))]
fn classify_child_chunk(vm: &Vm, chunk: ChunkId) -> ChildBody<'_> {
    let Some(entry) = vm.chunks.get(chunk) else {
        return ChildBody::Reject;
    };
    let lazy_rejects = |id: u32| {
        vm.lazy_store
            .entry(id)
            .is_none_or(|e| e.chunk_flags() & CHILD_REJECT != 0)
    };
    match &entry.storage {
        ChunkStorage::Resident(body) if body.lazy_id().is_none() => {
            ChildBody::Ready(body.as_body())
        }
        ChunkStorage::Resident(body) if body.flags.0 & CHILD_REJECT != 0 => ChildBody::Reject,
        ChunkStorage::Resident(_) => ChildBody::Pending,
        ChunkStorage::Lazy(id) if lazy_rejects(*id) => ChildBody::Reject,
        ChunkStorage::Lazy(_) => ChildBody::Pending,
        ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => ChildBody::Reject,
    }
}
// Analyzes a resident `\0ks_fields` initializer chunk after warmup into a flat inline plan.
// Any side effect, computed/private key, missing transition, or capture beyond `this` bails.
#[cfg(not(feature = "gc_zeal"))]
fn analyze_field_init_plan(
    vm: &mut Vm,
    constructor: ObjectId,
    target: Target,
    object: Value,
    lazy_pending: &mut bool,
) -> Option<FieldInitPlan> {
    let id = object.as_object()?;
    let (w0, _, w3) = vm.heap.array_header_words(id)?;
    let plain = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Ordinary.as_u8()) << 16);
    let mask = u64::from(!FLAG_CLEAN) | (0xFF << 16);
    if (w3 & mask) != plain {
        return None;
    }
    let start_shape = ShapeId(w0 as u32);
    if start_shape != ShapeId::EMPTY && !start_shape.is_dynamic() {
        return None;
    }
    let base_offset = if start_shape == ShapeId::EMPTY {
        0u16
    } else {
        vm.heap.shapes.shape(start_shape)?.prop_count()
    };
    if usize::from(base_offset) >= MAX_FIELD_INIT {
        return None;
    }
    let init_chunk = target.chunk;
    let storage = &vm.chunks.get(init_chunk)?.storage;
    if matches!(storage, ChunkStorage::Lazy(_))
        || matches!(storage, ChunkStorage::Resident(body) if body.lazy_id().is_some())
    {
        *lazy_pending = true;
        return None;
    }
    let ChunkStorage::Resident(body) = storage else {
        return None;
    };
    if !body.handlers().is_empty() {
        return None;
    }
    let (code_len, init_flags_bits) = (body.code.len(), body.flags.0);
    let reject = ChunkFlags::HAS_DYNAMIC_ENV
        | ChunkFlags::NEEDS_ARGUMENTS
        | ChunkFlags::SCAN_NEW_TARGET
        | ChunkFlags::SCAN_EXTRA_ARGS
        | ChunkFlags::GENERATOR
        | ChunkFlags::ASYNC;
    if init_flags_bits & reject != 0 {
        return None;
    }
    let mut reg_src = [FieldInitVal::None; MAX_TRACKED_REGS];
    reg_src[0] = FieldInitVal::This;
    let mut shape = start_shape;
    let mut count = 0usize;
    let mut fields = [FieldInitVal::None; MAX_FIELD_INIT];
    let mut seen = [Atom::INVALID; MAX_FIELD_INIT];
    let mut pending_names = [None; MAX_FIELD_INIT];
    let mut pending_name_count = 0usize;
    let mut pc = 0usize;
    while pc < code_len {
        let word = vm.chunks.get(init_chunk)?.as_resident()?.code[pc];
        match decode_op(word) {
            Opcode::Mov => {
                let op = Reg1BxReg::decode(word);
                let (dst, src) = (op.a(), op.src());
                if dst == 0
                    || usize::from(dst) >= MAX_TRACKED_REGS
                    || usize::from(src) >= MAX_TRACKED_REGS
                {
                    return None;
                }
                reg_src[usize::from(dst)] = reg_src[usize::from(src)];
                pc += 1;
            }
            Opcode::LoadPrim => {
                let op = Reg1Bx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return None;
                }
                let val = match op.bx() {
                    0 => Value::UNDEFINED,
                    1 => Value::NULL,
                    2 => Value::FALSE,
                    3 => Value::TRUE,
                    _ => return None,
                };
                reg_src[usize::from(dst)] = FieldInitVal::Const(val.to_bits());
                pc += 1;
            }
            Opcode::LoadSmi => {
                let op = Reg1Sbx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return None;
                }
                reg_src[usize::from(dst)] =
                    FieldInitVal::Const(Value::from_i32(i32::from(op.sbx())).to_bits());
                pc += 1;
            }
            Opcode::LoadConst => {
                let op = Reg1Bx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return None;
                }
                let const_idx = op.bx();
                let val = *vm
                    .chunks
                    .get(init_chunk)?
                    .as_resident()?
                    .consts
                    .get(usize::from(const_idx))?;
                reg_src[usize::from(dst)] = if !val.is_gc_managed() {
                    FieldInitVal::Const(val.to_bits())
                } else {
                    FieldInitVal::ConstIdx(const_idx)
                };
                pc += 1;
            }
            Opcode::GetPropIc => {
                let op = Reg2Ic::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS || op.b() != 0 {
                    return None;
                }
                let atom = vm
                    .chunks
                    .get(init_chunk)?
                    .as_resident()?
                    .ics
                    .get(usize::from(op.ic()))?
                    .atom;
                if crate::vm::call_cold::is_private_atom(atom) {
                    return None;
                }
                if let Some(pos) = seen[..count].iter().position(|&a| a == atom) {
                    reg_src[usize::from(dst)] = FieldInitVal::EarlierField(pos as u8);
                } else {
                    if start_shape == ShapeId::EMPTY {
                        return None;
                    }
                    let slot = vm.heap.shapes.lookup(start_shape, atom)?;
                    if slot.flags.is_accessor() || slot.offset >= base_offset {
                        return None;
                    }
                    reg_src[usize::from(dst)] = FieldInitVal::StartProp(slot.offset as u8);
                }
                pc += 1;
            }
            Opcode::DefinePropIc => {
                let op = Reg2Ic::decode(word);
                if op.a() != 0 || usize::from(op.b()) >= MAX_TRACKED_REGS {
                    return None;
                }
                let src = reg_src[usize::from(op.b())];
                if matches!(src, FieldInitVal::None) {
                    return None;
                }
                let atom = vm
                    .chunks
                    .get(init_chunk)?
                    .as_resident()?
                    .ics
                    .get(usize::from(op.ic()))?
                    .atom;
                if crate::vm::call_cold::is_private_atom(atom)
                    || vm.atoms.resolve(atom) == Some("__proto__")
                    || crate::vm::property_cold::atom_index(vm, atom).is_some()
                    || seen[..count].contains(&atom)
                    || usize::from(base_offset) + count >= MAX_FIELD_INIT
                {
                    return None;
                }
                if start_shape != ShapeId::EMPTY
                    && vm.heap.shapes.lookup(start_shape, atom).is_some()
                {
                    return None;
                }
                let next = vm
                    .heap
                    .shapes
                    .find_transition(shape, atom, PropertyFlags::DEFAULT)?;
                if vm.heap.shapes.shape(next)?.last_slot().offset != base_offset + count as u16 {
                    return None;
                }
                fields[count] = src;
                seen[count] = atom;
                shape = next;
                count += 1;
                pc += 1;
            }
            Opcode::Ext => {
                let payload = *vm.chunks.get(init_chunk)?.as_resident()?.code.get(pc + 1)?;
                let op_byte = decode_a(word);
                if op_byte == ExtOp::NewClosure as u8 {
                    let dst = decode_bx(word) as u8;
                    if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                        return None;
                    }
                    let child_index = u16::try_from(payload).ok()?;
                    let child_chunk = *vm
                        .chunks
                        .get(init_chunk)?
                        .as_resident()?
                        .child_chunks()
                        .get(usize::from(child_index))?;
                    let child_body = match classify_child_chunk(vm, child_chunk) {
                        ChildBody::Ready(body) => body,
                        ChildBody::Pending => {
                            *lazy_pending = true;
                            return None;
                        }
                        ChildBody::Reject => return None,
                    };
                    if child_body.param_count != 0
                        || child_body.expected_slots != 0
                        || child_body.flags.0 & CHILD_REJECT != 0
                    {
                        return None;
                    }
                    let capture_this = match child_body.upvalues.as_slice() {
                        [] => false,
                        &[desc] if desc.is_local && desc.index == 0 => true,
                        _ => return None,
                    };
                    if child_body.flags.has(ChunkFlags::ARROW)
                        && !arrow_avoids_home(&child_body.code)
                    {
                        return None;
                    }
                    reg_src[usize::from(dst)] = FieldInitVal::Closure {
                        chunk: child_chunk,
                        capture_this,
                    };
                } else if op_byte == ExtOp::DefineComputedProp as u8 {
                    if (payload >> 24) as u8 != (DEFINE_OWN | PropertyFlags::CONFIGURABLE.0) {
                        return None;
                    }
                    let target_reg = usize::from(payload as u8);
                    let key_reg = usize::from((payload >> 8) as u8);
                    let val_reg = usize::from((payload >> 16) as u8);
                    if target_reg >= MAX_TRACKED_REGS
                        || key_reg >= MAX_TRACKED_REGS
                        || val_reg >= MAX_TRACKED_REGS
                    {
                        return None;
                    }
                    let FieldInitVal::Closure {
                        chunk: child_chunk, ..
                    } = reg_src[target_reg]
                    else {
                        return None;
                    };
                    let (key_str, name_str) = {
                        let body = vm.chunks.get(init_chunk)?.as_resident()?;
                        let key_val = match reg_src[key_reg] {
                            FieldInitVal::ConstIdx(i) => *body.consts.get(usize::from(i))?,
                            FieldInitVal::Const(bits) => Value(bits),
                            _ => return None,
                        };
                        let name_val = match reg_src[val_reg] {
                            FieldInitVal::ConstIdx(i) => *body.consts.get(usize::from(i))?,
                            FieldInitVal::Const(bits) => Value(bits),
                            _ => return None,
                        };
                        (key_val.as_string()?, name_val.as_string()?)
                    };
                    if crate::vm::string_key::find_string_atom(vm, key_str) != Some(Atom::NAME) {
                        return None;
                    }
                    let expected_name = crate::vm::string_key::find_string_atom(vm, name_str)?;
                    if expected_name.is_invalid() {
                        return None;
                    }
                    let current_name = vm.chunks.get(child_chunk)?.property_name();
                    if current_name != expected_name
                        && (!current_name.is_invalid() || pending_name_count >= MAX_FIELD_INIT)
                    {
                        return None;
                    }
                    if current_name != expected_name {
                        pending_names[pending_name_count] = Some((child_chunk, expected_name));
                        pending_name_count += 1;
                    }
                } else {
                    return None;
                }
                pc += 2;
            }
            Opcode::Return => {
                let op = ReturnOperands::decode(word);
                if op.bx() != RETURN_UNDEFINED
                    && !(op.bx() == 0
                        && matches!(
                            reg_src.get(usize::from(op.a())).copied(),
                            Some(FieldInitVal::Const(bits)) if bits == Value::UNDEFINED.to_bits()
                        ))
                {
                    return None;
                }
                if count == 0 {
                    return None;
                }
                for (child_chunk, expected_name) in pending_names[..pending_name_count]
                    .iter()
                    .flatten()
                    .copied()
                {
                    if let Some(body) = vm
                        .chunks
                        .get_mut(child_chunk)
                        .and_then(|c| c.as_verified_mut())
                        && body.property_name().is_invalid()
                    {
                        body.set_inferred_name(expected_name);
                    }
                }
                return Some(FieldInitPlan {
                    constructor_raw: constructor.raw(),
                    code_epoch: vm.chunks.evictions(),
                    gc_count: vm.heap.gc_count(),
                    state: STATE_PLAN,
                    init_only_ctor: is_init_only_base_ctor(vm, constructor),
                    count: count as u8,
                    base_offset: base_offset as u8,
                    init_chunk: Some(init_chunk),
                    start_shape,
                    end_shape: shape,
                    fields,
                });
            }
            _ => return None,
        }
    }
    None
}
#[cfg(test)]
#[path = "field_init_tests.rs"]
mod tests;
