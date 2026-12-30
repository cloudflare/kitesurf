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
enum FlatFieldSrc {
    Param(u8),
    Const(Value),
}

#[derive(Clone, Copy)]
pub(super) struct FlatCtorPlan {
    pub(super) chunk: u32,
    pub(super) code_epoch: u32,
    pub(super) shape: ShapeId,
    pub(super) count: u8,
    pub(super) param_mask: u8,
    pub(super) fields: [u64; MAX_FLAT_FIELDS],
}

impl FlatCtorPlan {
    pub(super) const EMPTY: Self = Self {
        chunk: 0,
        code_epoch: 0,
        shape: ShapeId::EMPTY,
        count: 0,
        param_mask: 0,
        fields: [0; MAX_FLAT_FIELDS],
    };
}

enum FlatAnalysis {
    Plan(FlatCtorPlan),
    Never,
    Transient,
}

// Only non-GC constants, non-private/non-index/non-`__proto__` properties, and sequential
// default-flag transitions qualify; dirty prototypes clear the cached bit.
fn analyze_flat_ctor(
    vm: &Vm,
    chunk: ChunkId,
    entry: Entry,
    class: SlabClass,
    code_epoch: u32,
) -> FlatAnalysis {
    if entry.has(Entry::CONSTRUCTS_DERIVED) {
        return FlatAnalysis::Never;
    }
    if class == SlabClass::Class0 {
        return FlatAnalysis::Transient;
    }
    let Some(body) = vm.chunks.get(chunk).and_then(|c| c.as_resident()) else {
        return FlatAnalysis::Transient;
    };
    let reject = ChunkFlags::HAS_DYNAMIC_ENV
        | ChunkFlags::NEEDS_ARGUMENTS
        | ChunkFlags::SCAN_NEW_TARGET
        | ChunkFlags::SCAN_EXTRA_ARGS
        | ChunkFlags::GENERATOR
        | ChunkFlags::ASYNC
        | ChunkFlags::ARROW;
    if body.flags.0 & reject != 0 || usize::from(body.param_count) >= MAX_TRACKED_REGS {
        return FlatAnalysis::Never;
    }
    let param_count = usize::from(body.param_count);
    let mut reg_src: [Option<FlatFieldSrc>; MAX_TRACKED_REGS] = [None; MAX_TRACKED_REGS];
    for (r, slot) in reg_src.iter_mut().enumerate().skip(1).take(param_count) {
        *slot = Some(FlatFieldSrc::Param(r as u8));
    }
    let inline_cap = usize::from(class.inline_slots()).min(MAX_FLAT_FIELDS);
    let mut shape = ShapeId::EMPTY;
    let mut count = 0usize;
    let mut param_mask = 0u8;
    let mut fields = [0u64; MAX_FLAT_FIELDS];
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
                    return FlatAnalysis::Never;
                }
                reg_src[usize::from(dst)] = reg_src[usize::from(src)];
            }
            Opcode::LoadPrim => {
                let op = Reg1Bx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return FlatAnalysis::Never;
                }
                let val = match op.bx() {
                    0 => Value::UNDEFINED,
                    1 => Value::NULL,
                    2 => Value::FALSE,
                    3 => Value::TRUE,
                    _ => return FlatAnalysis::Never,
                };
                reg_src[usize::from(dst)] = Some(FlatFieldSrc::Const(val));
            }
            Opcode::LoadSmi => {
                let op = Reg1Sbx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return FlatAnalysis::Never;
                }
                let val = Value::from_i32(i32::from(op.sbx()));
                reg_src[usize::from(dst)] = Some(FlatFieldSrc::Const(val));
            }
            Opcode::LoadConst => {
                let op = Reg1Bx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return FlatAnalysis::Never;
                }
                let Some(&val) = body.consts.get(usize::from(op.bx())) else {
                    return FlatAnalysis::Never;
                };
                reg_src[usize::from(dst)] =
                    (!val.is_gc_managed()).then_some(FlatFieldSrc::Const(val));
            }
            Opcode::SetPropIc | Opcode::DefinePropIc => {
                let op = Reg2Ic::decode(word);
                if op.a() != 0 {
                    return FlatAnalysis::Never;
                }
                let Some(field_src) = reg_src.get(usize::from(op.b())).copied().flatten() else {
                    return FlatAnalysis::Never;
                };
                let Some(ic) = body.ics.get(usize::from(op.ic())) else {
                    return FlatAnalysis::Never;
                };
                let atom = ic.atom;
                if crate::vm::call_cold::is_private_atom(atom)
                    || vm.atoms.resolve(atom) == Some("__proto__")
                    || crate::vm::property_cold::atom_index(vm, atom).is_some()
                    || seen[..count].contains(&atom)
                    || count >= MAX_FLAT_FIELDS
                {
                    return FlatAnalysis::Never;
                }
                if count >= inline_cap {
                    return FlatAnalysis::Transient;
                }
                let Some(next) =
                    vm.heap
                        .shapes
                        .find_transition(shape, atom, PropertyFlags::DEFAULT)
                else {
                    return FlatAnalysis::Transient;
                };
                let Some(next_data) = vm.heap.shapes.shape(next) else {
                    return FlatAnalysis::Transient;
                };
                if next_data.last_slot().offset != count as u16 {
                    return FlatAnalysis::Never;
                }
                match field_src {
                    FlatFieldSrc::Param(idx) => {
                        param_mask |= 1u8 << count;
                        fields[count] = u64::from(idx);
                    }
                    FlatFieldSrc::Const(val) => {
                        fields[count] = val.to_bits();
                    }
                }
                shape = next;
                seen[count] = atom;
                count += 1;
            }
            Opcode::Return => {
                let op = ReturnOperands::decode(word);
                if op.bx() == RETURN_UNDEFINED || (op.bx() == 0 && op.a() == 0) {
                    return if count > 0 {
                        FlatAnalysis::Plan(FlatCtorPlan {
                            chunk: chunk.0.get(),
                            code_epoch,
                            shape,
                            count: count as u8,
                            param_mask,
                            fields,
                        })
                    } else {
                        FlatAnalysis::Never
                    };
                }
                return FlatAnalysis::Never;
            }
            _ => return FlatAnalysis::Never,
        }
    }
    FlatAnalysis::Never
}

// Reuses cached flat plans across `clear_ctor_cache`, memoizes permanent rejections on
// `ChunkFlags`, and skips `CTOR_FLAT_BIT` whenever `proto` is not clean for additions.
pub(super) fn prepare_flat_ctor(
    vm: &mut Vm,
    cache_slot: usize,
    proto: ObjectId,
    chunk: ChunkId,
    entry: Entry,
    class: SlabClass,
    evictions: u32,
) -> bool {
    if entry.has(Entry::CONSTRUCTS_DERIVED) || class == SlabClass::Class0 {
        return false;
    }
    let Some(body) = vm.chunks.get(chunk).and_then(|c| c.as_resident()) else {
        return false;
    };
    if body.flags.has(ChunkFlags::NOT_FLAT_CTOR) {
        return false;
    }
    let proto_raw = proto.raw();
    if !vm.heap.shapes.is_clean_add_proto(proto_raw) && vm.heap.shapes.is_known_add_proto(proto_raw)
    {
        return false;
    }
    if let Some(plans) = vm.constructor_shapes.flat_ctors.as_deref() {
        let existing = &plans[cache_slot];
        if existing.chunk == chunk.0.get() && existing.code_epoch == evictions {
            return usize::from(existing.count) <= usize::from(class.inline_slots())
                && crate::vm::ic::ensure_clean_add_proto(vm, proto);
        }
    }
    match analyze_flat_ctor(vm, chunk, entry, class, evictions) {
        FlatAnalysis::Plan(plan) => {
            if !crate::vm::ic::ensure_clean_add_proto(vm, proto) {
                return false;
            }
            vm.constructor_shapes.flat_ctors.get_or_insert_with(|| {
                alloc::boxed::Box::new([FlatCtorPlan::EMPTY; super::CTOR_CACHE_ENTRIES])
            })[cache_slot] = plan;
            true
        }
        FlatAnalysis::Never => {
            if let Some(body) = vm.chunks.get_mut(chunk).and_then(|c| c.as_verified_mut()) {
                body.mark_not_flat_ctor();
            }
            false
        }
        FlatAnalysis::Transient => false,
    }
}

#[inline(always)]
fn resolve_field(
    param_mask: u8,
    raw: u64,
    slot_idx: usize,
    regs: &[Value],
    base: usize,
    argc: u8,
) -> Value {
    if param_mask & (1u8 << slot_idx) != 0 {
        let idx = raw as u8;
        if idx <= argc {
            regs.get(base + usize::from(idx))
                .copied()
                .unwrap_or(Value::UNDEFINED)
        } else {
            Value::UNDEFINED
        }
    } else {
        Value(raw)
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
        if !vm.heap.shapes.is_clean_add_proto(proto_id.raw())
            && !revalidate_flat_proto(vm, cache_slot, proto_id)
        {
            return None;
        }
        let plan = &vm.constructor_shapes.flat_ctors.as_deref()?[cache_slot];
        let shape = plan.shape;
        let count = plan.count;
        let param_mask = plan.param_mask;
        let regs = vm.regs.as_slice();
        if count <= 2 {
            let v0 = resolve_field(param_mask, plan.fields[0], 0, regs, base, argc);
            let v1 = if count == 2 {
                resolve_field(param_mask, plan.fields[1], 1, regs, base, argc)
            } else {
                Value::UNDEFINED
            };
            return Some(
                vm.heap
                    .alloc_ordinary_pair_fast(class, shape, proto, v0, v1),
            );
        }
        Some(construct_flat_many(
            vm, cache_slot, class, proto, base, argc,
        ))
    }
    #[cfg(feature = "gc_zeal")]
    {
        let _ = (cache_slot, class, proto, base, argc);
        None
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn revalidate_flat_proto(vm: &mut Vm, cache_slot: usize, proto_id: ObjectId) -> bool {
    if crate::vm::ic::ensure_clean_add_proto(vm, proto_id) {
        return true;
    }
    if let Some(table) = vm.constructor_shapes.ctor_cache.as_deref_mut() {
        table[cache_slot].shape_slot_class &= !(u64::from(super::CTOR_FLAT_BIT) << 32);
    }
    false
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(never)]
fn construct_flat_many(
    vm: &mut Vm,
    cache_slot: usize,
    class: SlabClass,
    proto: Option<ObjectId>,
    base: usize,
    argc: u8,
) -> ObjectId {
    let mut vals = [Value::UNDEFINED; MAX_FLAT_FIELDS];
    let shape = {
        let Some(plans) = vm.constructor_shapes.flat_ctors.as_deref() else {
            return vm.heap.alloc_ordinary_empty_fast(class, proto);
        };
        let plan = &plans[cache_slot];
        let count = usize::from(plan.count);
        let param_mask = plan.param_mask;
        let regs = vm.regs.as_slice();
        for (idx, (slot, &raw)) in vals.iter_mut().zip(&plan.fields[..count]).enumerate() {
            *slot = resolve_field(param_mask, raw, idx, regs, base, argc);
        }
        plan.shape
    };
    vm.heap.alloc_ordinary_flat_fast(class, shape, proto, &vals)
}

#[cfg(test)]
#[path = "flat_ctor_tests.rs"]
mod tests;
