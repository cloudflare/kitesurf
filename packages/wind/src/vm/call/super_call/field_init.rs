// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frame-free execution for simple class field initializers (constants, parameterless closures,
//! and simple `this` reads), skipping the hidden initializer frame and open upvalues on hits.

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkFlags, DEFINE_OWN, ExtOp, Opcode, RETURN_UNDEFINED, Reg1Bx, Reg1BxReg, Reg1Sbx, Reg2Ic,
    ReturnOperands, decode_a, decode_bx, decode_op,
};
use crate::heap::{FLAG_CLEAN, FLAG_EXTENSIBLE, ObjectKind, UpvalueCell};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::super::super::Vm;
use super::super::leave::PackedResume;
use super::super::start::{Target, closure_payload};

pub(in crate::vm::call) const FIELD_INIT_PLAN_ENTRIES: usize = 64;
const MAX_FIELD_INIT: usize = 8;
const MAX_TRACKED_REGS: usize = 32;

const STATE_EMPTY: u8 = 0;
const STATE_WARMING: u8 = 1;
const STATE_PLAN: u8 = 2;
const STATE_REJECTED: u8 = 3;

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
        if let Some(plan) = analyze_field_init_plan(vm, constructor, target, object) {
            let table = vm.call_cache.field_init_plans_mut();
            table[slot] = plan;
            if execute_field_init_plan(vm, slot, object) {
                return PackedResume::same_frame(vm, reg_base, instr_pc + 2);
            }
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
            .map(|table| table[slot].fields[idx])
        else {
            return false;
        };
        vals[idx] = match field {
            FieldInitVal::Const(bits) => Value(bits),
            FieldInitVal::ConstIdx(const_idx) => {
                let Some(init_chunk) = init_chunk else {
                    return false;
                };
                let Some(&val) = vm
                    .chunks
                    .get(init_chunk)
                    .and_then(|c| c.as_resident())
                    .and_then(|body| body.consts.get(usize::from(const_idx)))
                else {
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

// Analyzes a resident `\0ks_fields` initializer chunk after warmup into a flat inline plan.
// Any side effect, computed/private key, missing transition, or capture beyond `this` bails.
#[cfg(not(feature = "gc_zeal"))]
fn analyze_field_init_plan(
    vm: &mut Vm,
    constructor: ObjectId,
    target: Target,
    object: Value,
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
    let (code_len, init_flags_bits) = {
        let body = vm.chunks.get(init_chunk)?.as_resident()?;
        if body.lazy_id().is_some() || !body.handlers().is_empty() {
            return None;
        }
        (body.code.len(), body.flags.0)
    };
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
                    let child_body = vm.chunks.get(child_chunk)?.as_resident()?;
                    if child_body.lazy_id().is_some()
                        || child_body.param_count != 0
                        || child_body.expected_slots != 0
                        || child_body.flags.0
                            & (ChunkFlags::GENERATOR
                                | ChunkFlags::ASYNC
                                | ChunkFlags::CONSTRUCTOR
                                | ChunkFlags::DERIVED_CTOR
                                | ChunkFlags::BOUND)
                            != 0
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
                    if expected_name.is_invalid()
                        || vm.chunks.get(child_chunk)?.property_name() != expected_name
                    {
                        return None;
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
                return Some(FieldInitPlan {
                    constructor_raw: constructor.raw(),
                    code_epoch: vm.chunks.evictions(),
                    gc_count: vm.heap.gc_count(),
                    state: STATE_PLAN,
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
