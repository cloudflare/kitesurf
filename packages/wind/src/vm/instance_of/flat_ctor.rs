// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Straight-line constructors that only assign inline fields on `this` from parameters or
//! non-GC constants can allocate their finished instance without pushing a call frame.

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkFlags, Entry, Opcode, RETURN_UNDEFINED, Reg1Bx, Reg1BxReg, Reg1Sbx, Reg2Ic,
    ReturnOperands, decode_op,
};
use crate::heap::SlabClass;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::Vm;

pub(super) const MAX_FLAT_FIELDS: usize = 8;
const MAX_TRACKED_REGS: usize = 32;

#[derive(Clone, Copy)]
pub(super) enum FlatFieldSrc {
    Param(u8),
    Const(Value),
}

impl FlatFieldSrc {
    const UNDEF: Self = Self::Const(Value::UNDEFINED);
}

#[derive(Clone, Copy)]
pub(super) struct FlatCtorPlan {
    pub(super) shape: ShapeId,
    pub(super) count: u8,
    pub(super) fields: [FlatFieldSrc; MAX_FLAT_FIELDS],
}

impl FlatCtorPlan {
    pub(super) const EMPTY: Self = Self {
        shape: ShapeId::EMPTY,
        count: 0,
        fields: [FlatFieldSrc::UNDEF; MAX_FLAT_FIELDS],
    };
}

// Only non-GC constants, non-private/non-index/non-`__proto__` properties, and sequential
// default-flag transitions qualify; `is_clean_add_proto` and cache clearing invalidate plans.
pub(super) fn analyze_flat_ctor(
    vm: &Vm,
    chunk: ChunkId,
    entry: Entry,
    class: SlabClass,
) -> Option<FlatCtorPlan> {
    if entry.has(Entry::CONSTRUCTS_DERIVED) || class == SlabClass::Class0 {
        return None;
    }
    let body = vm.chunks.get(chunk)?.as_resident()?;
    let reject = ChunkFlags::HAS_DYNAMIC_ENV
        | ChunkFlags::NEEDS_ARGUMENTS
        | ChunkFlags::SCAN_NEW_TARGET
        | ChunkFlags::SCAN_EXTRA_ARGS
        | ChunkFlags::GENERATOR
        | ChunkFlags::ASYNC
        | ChunkFlags::ARROW;
    if body.flags.0 & reject != 0 {
        return None;
    }
    let param_count = usize::from(body.param_count);
    if param_count >= MAX_TRACKED_REGS {
        return None;
    }
    let mut reg_src: [Option<FlatFieldSrc>; MAX_TRACKED_REGS] = [None; MAX_TRACKED_REGS];
    for (r, slot) in reg_src.iter_mut().enumerate().skip(1).take(param_count) {
        *slot = Some(FlatFieldSrc::Param(r as u8));
    }
    let inline_cap = usize::from(class.inline_slots()).min(MAX_FLAT_FIELDS);
    let mut shape = ShapeId::EMPTY;
    let mut count = 0usize;
    let mut fields = [FlatFieldSrc::UNDEF; MAX_FLAT_FIELDS];
    let mut seen = [Atom::INVALID; MAX_FLAT_FIELDS];
    for &word in &body.code {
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
                reg_src[usize::from(dst)] = Some(FlatFieldSrc::Const(val));
            }
            Opcode::LoadSmi => {
                let op = Reg1Sbx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return None;
                }
                let val = Value::from_i32(i32::from(op.sbx()));
                reg_src[usize::from(dst)] = Some(FlatFieldSrc::Const(val));
            }
            Opcode::LoadConst => {
                let op = Reg1Bx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return None;
                }
                let val = *body.consts.get(usize::from(op.bx()))?;
                reg_src[usize::from(dst)] =
                    (!val.is_gc_managed()).then_some(FlatFieldSrc::Const(val));
            }
            Opcode::SetPropIc | Opcode::DefinePropIc => {
                let op = Reg2Ic::decode(word);
                if op.a() != 0 {
                    return None;
                }
                let field_src = reg_src.get(usize::from(op.b())).copied().flatten()?;
                let atom = body.ics.get(usize::from(op.ic()))?.atom;
                if crate::vm::call_cold::is_private_atom(atom)
                    || vm.atoms.resolve(atom) == Some("__proto__")
                    || crate::vm::property_cold::atom_index(vm, atom).is_some()
                    || seen[..count].contains(&atom)
                    || count >= inline_cap
                {
                    return None;
                }
                let next = vm
                    .heap
                    .shapes
                    .find_transition(shape, atom, PropertyFlags::DEFAULT)?;
                if vm.heap.shapes.shape(next)?.last_slot().offset != count as u16 {
                    return None;
                }
                shape = next;
                seen[count] = atom;
                fields[count] = field_src;
                count += 1;
            }
            Opcode::Return => {
                let op = ReturnOperands::decode(word);
                if op.bx() == RETURN_UNDEFINED || (op.bx() == 0 && op.a() == 0) {
                    return (count > 0).then_some(FlatCtorPlan {
                        shape,
                        count: count as u8,
                        fields,
                    });
                }
                return None;
            }
            _ => return None,
        }
    }
    None
}

#[inline(always)]
fn resolve_src(src: FlatFieldSrc, regs: &[Value], base: usize, argc: u8) -> Value {
    match src {
        FlatFieldSrc::Param(idx) => {
            if idx <= argc {
                regs.get(base + usize::from(idx))
                    .copied()
                    .unwrap_or(Value::UNDEFINED)
            } else {
                Value::UNDEFINED
            }
        }
        FlatFieldSrc::Const(val) => val,
    }
}

// Kept out of line so non-flat constructors in `push_construct_fast_slot` keep their
// small frame and zero stack loads on both native x86-64 and Wasm.
#[inline(never)]
pub(in crate::vm) fn try_construct_flat_slot(
    vm: &mut Vm,
    cache_slot: usize,
    class: SlabClass,
    proto: Option<ObjectId>,
    base: usize,
    argc: u8,
) -> Option<ObjectId> {
    #[cfg(not(feature = "gc_zeal"))]
    {
        let proto_id = proto?;
        if !vm.heap.shapes.is_clean_add_proto(proto_id.raw()) {
            return None;
        }
        let plan = vm.constructor_shapes.flat_ctors.as_deref()?[cache_slot];
        let regs = vm.regs.as_slice();
        if plan.count <= 2 {
            let v0 = resolve_src(plan.fields[0], regs, base, argc);
            let v1 = if plan.count == 2 {
                resolve_src(plan.fields[1], regs, base, argc)
            } else {
                Value::UNDEFINED
            };
            return Some(
                vm.heap
                    .alloc_ordinary_pair_fast(class, plan.shape, proto, v0, v1),
            );
        }
        Some(construct_flat_many(vm, plan, class, proto, base, argc))
    }
    #[cfg(feature = "gc_zeal")]
    {
        let _ = (cache_slot, class, proto, base, argc);
        None
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(never)]
fn construct_flat_many(
    vm: &mut Vm,
    plan: FlatCtorPlan,
    class: SlabClass,
    proto: Option<ObjectId>,
    base: usize,
    argc: u8,
) -> ObjectId {
    let mut vals = [Value::UNDEFINED; MAX_FLAT_FIELDS];
    let count = usize::from(plan.count);
    let regs = vm.regs.as_slice();
    for (slot, &src) in vals.iter_mut().zip(&plan.fields[..count]) {
        *slot = resolve_src(src, regs, base, argc);
    }
    vm.heap
        .alloc_ordinary_flat_fast(class, plan.shape, proto, &vals)
}

#[cfg(test)]
#[path = "flat_ctor_tests.rs"]
mod tests;
