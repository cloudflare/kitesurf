// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct-mapped caches for derived class constructors and `super(...)` parent resolution.
//! Kept outside `instance_of` and lazily allocated so VMs without subclasses pay no memory.

use crate::atom::Atom;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::builtins::function::FLAG_BOUND;
use crate::compiler::bytecode::{
    ChunkFlags, Entry, Opcode, RETURN_UNDEFINED, Reg1Bx, Reg1BxReg, Reg1Sbx, Reg2Ic,
    ReturnOperands, decode_op,
};
use crate::heap::{FLAG_CTOR, FLAG_DYNAMIC_CTOR, SlabClass};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};

use super::super::super::Vm;
use super::super::super::dispatch_cold::Resume;
use super::super::super::frame::{FRAME_IS_CONSTRUCT, FRAME_IS_SAMPLED, FRAME_IS_SUPER, MAX_CALL_DEPTH};
use super::super::super::instance_of::constructor_prototype_with_header;
use super::super::leave::PackedResume;
use super::super::start::{Place, Target, closure_parts, find, push, target_cached};
use super::super::{instance, is_default_derived_ctor};
use super::{builtin, copy_ctor_args, ctor_ways, new_target_cold, set_caller_pc, store_reg};

pub(in crate::vm::call) const DERIVED_CACHE_ENTRIES: usize = 64;

const KIND_EMPTY: u8 = 0;
const KIND_DEFAULT_JS_BASE: u8 = 1;
const KIND_DEFAULT_JS_DERIVED: u8 = 2;
const KIND_OWN_DERIVED: u8 = 3;

const SUPER_EMPTY: u8 = 0;
const SUPER_JS_BASE: u8 = 1;
const SUPER_JS_DERIVED: u8 = 2;
const SUPER_JS_TRIVIAL: u8 = 3;
const SUPER_JS_FLAT: u8 = 4;
const MAX_SUPER_FLAT_FIELDS: usize = 8;
const MAX_TRACKED_REGS: usize = 32;

#[derive(Clone, Copy)]
enum FlatFieldSrc {
    Param(u8),
    Const(Value),
}

/// Precomputed shape and inline field sources for a flat non-derived `super(...)` target.
/// Guarded by the matching `SuperCtorEntry` slot and cleared whenever that entry is dropped.
#[derive(Clone, Copy)]
pub(in crate::vm::call) struct SuperFlatPlan {
    pub(in crate::vm::call) shape: ShapeId,
    pub(in crate::vm::call) count: u8,
    pub(in crate::vm::call) param_mask: u8,
    pub(in crate::vm::call) fields: [u64; MAX_SUPER_FLAT_FIELDS],
}

impl SuperFlatPlan {
    pub(in crate::vm::call) const EMPTY: Self = Self {
        shape: ShapeId::EMPTY,
        count: 0,
        param_mask: 0,
        fields: [0; MAX_SUPER_FLAT_FIELDS],
    };
}

enum SuperPlanKind {
    Trivial,
    Flat(SuperFlatPlan),
}

// Classifies a non-derived parent constructor as trivial or inline-flat for `class`.
// Rejects `new.target`, GC constants, branches, duplicates, private/index keys, and overflow.
fn analyze_flat_super(vm: &Vm, target: Target, class: SlabClass) -> Option<SuperPlanKind> {
    if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        return None;
    }
    let body = vm.chunks.get(target.chunk)?.as_resident()?;
    let reject = ChunkFlags::HAS_DYNAMIC_ENV
        | ChunkFlags::NEEDS_ARGUMENTS
        | ChunkFlags::SCAN_NEW_TARGET
        | ChunkFlags::SCAN_EXTRA_ARGS
        | ChunkFlags::GENERATOR
        | ChunkFlags::ASYNC
        | ChunkFlags::ARROW;
    if body.flags.0 & reject != 0 || usize::from(body.param_count) >= MAX_TRACKED_REGS {
        return None;
    }
    let param_count = usize::from(body.param_count);
    let mut reg_src: [Option<FlatFieldSrc>; MAX_TRACKED_REGS] = [None; MAX_TRACKED_REGS];
    for (r, slot) in reg_src.iter_mut().enumerate().skip(1).take(param_count) {
        *slot = Some(FlatFieldSrc::Param(r as u8));
    }
    let inline_cap = usize::from(class.inline_slots()).min(MAX_SUPER_FLAT_FIELDS);
    let mut shape = ShapeId::EMPTY;
    let mut count = 0usize;
    let mut param_mask = 0u8;
    let mut fields = [0u64; MAX_SUPER_FLAT_FIELDS];
    let mut seen = [Atom::INVALID; MAX_SUPER_FLAT_FIELDS];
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
                reg_src[usize::from(dst)] =
                    Some(FlatFieldSrc::Const(Value::from_i32(i32::from(op.sbx()))));
            }
            Opcode::LoadConst => {
                let op = Reg1Bx::decode(word);
                let dst = op.a();
                if dst == 0 || usize::from(dst) >= MAX_TRACKED_REGS {
                    return None;
                }
                let &val = body.consts.get(usize::from(op.bx()))?;
                reg_src[usize::from(dst)] =
                    (!val.is_gc_managed()).then_some(FlatFieldSrc::Const(val));
            }
            Opcode::SetPropIc | Opcode::DefinePropIc => {
                if class == SlabClass::Class0 || body.flags.has(ChunkFlags::NOT_FLAT_CTOR) {
                    return None;
                }
                let op = Reg2Ic::decode(word);
                if op.a() != 0 {
                    return None;
                }
                let field_src = reg_src.get(usize::from(op.b())).copied().flatten()?;
                let ic = body.ics.get(usize::from(op.ic()))?;
                let atom = ic.atom;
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
                let returns_this = op.bx() == RETURN_UNDEFINED
                    || (op.bx() == 0
                        && (op.a() == 0
                            || matches!(
                                reg_src.get(usize::from(op.a())).copied().flatten(),
                                Some(FlatFieldSrc::Const(v)) if !v.is_object()
                            )));
                if !returns_this {
                    return None;
                }
                return if count == 0 {
                    Some(SuperPlanKind::Trivial)
                } else {
                    Some(SuperPlanKind::Flat(SuperFlatPlan {
                        shape,
                        count: count as u8,
                        param_mask,
                        fields,
                    }))
                };
            }
            _ => return None,
        }
    }
    None
}

#[inline(always)]
fn derived_slot(id: ObjectId) -> usize {
    (id.raw().wrapping_mul(0x9E37_79B1) >> 26) as usize
}

/// Cached layout and entry target for a settled derived or default-derived JS constructor.
/// `expected_word0` guards both constructor shape and direct parent against `setPrototypeOf`.
#[derive(Clone, Copy)]
pub(in crate::vm::call) struct DerivedCtorEntry {
    pub(in crate::vm::call) callee_raw: u32,
    pub(in crate::vm::call) code_epoch: u32,
    pub(in crate::vm::call) gc_count: u64,
    pub(in crate::vm::call) expected_word0: u64,
    pub(in crate::vm::call) proto_bits: u64,
    pub(in crate::vm::call) proto_epoch: u32,
    pub(in crate::vm::call) proto_slot: u16,
    pub(in crate::vm::call) hops: u16,
    pub(in crate::vm::call) class: u8,
    pub(in crate::vm::call) kind: u8,
    pub(in crate::vm::call) target: Option<Target>,
}

impl DerivedCtorEntry {
    pub(in crate::vm::call) const EMPTY: Self = Self {
        callee_raw: 0,
        code_epoch: u32::MAX,
        gc_count: u64::MAX,
        expected_word0: 0,
        proto_bits: 0,
        proto_epoch: 0,
        proto_slot: 0,
        hops: 0,
        class: 0,
        kind: KIND_EMPTY,
        target: None,
    };
}

/// Cached parent target and instance slab class for `super(...)` when `new.target === closure`.
/// Multi-hop chains additionally watch intermediate parents via `proto_epoch`.
#[derive(Clone, Copy)]
pub(in crate::vm::call) struct SuperCtorEntry {
    pub(in crate::vm::call) closure_raw: u32,
    pub(in crate::vm::call) code_epoch: u32,
    pub(in crate::vm::call) gc_count: u64,
    pub(in crate::vm::call) expected_word0: u64,
    pub(in crate::vm::call) proto_bits: u64,
    pub(in crate::vm::call) proto_epoch: u32,
    pub(in crate::vm::call) proto_slot: u16,
    pub(in crate::vm::call) hops: u16,
    pub(in crate::vm::call) class: u8,
    pub(in crate::vm::call) kind: u8,
    pub(in crate::vm::call) target: Option<Target>,
}

impl SuperCtorEntry {
    pub(in crate::vm::call) const EMPTY: Self = Self {
        closure_raw: 0,
        code_epoch: u32::MAX,
        gc_count: u64::MAX,
        expected_word0: 0,
        proto_bits: 0,
        proto_epoch: 0,
        proto_slot: 0,
        hops: 0,
        class: 0,
        kind: SUPER_EMPTY,
        target: None,
    };
}

fn inline_proto_slot(
    vm: &Vm,
    callee: ObjectId,
    g0: [u64; 2],
    g1: [u64; 2],
    proto: ObjectId,
) -> Option<(u16, u64)> {
    let shape = ShapeId(g0[0] as u32);
    if !shape.is_dynamic() {
        return None;
    }
    let slot = vm.heap.shapes.lookup(shape, Atom::PROTOTYPE)?;
    if slot.flags.is_accessor() {
        return None;
    }
    let inline_cap = ((g1[1] >> 24) & 0xFF) as u16;
    if slot.offset >= inline_cap {
        return None;
    }
    let cell = vm
        .heap
        .cells
        .get(callee.raw() as usize + 2 + ((slot.offset >> 1) as usize))?;
    let bits = cell[(slot.offset & 1) as usize];
    (Value(bits).as_object() == Some(proto)).then_some((slot.offset, bits))
}

fn is_resident_non_lazy(vm: &Vm, target: Target) -> bool {
    vm.chunks
        .get(target.chunk)
        .and_then(|chunk| chunk.as_resident())
        .is_some_and(|body| body.lazy_id().is_none())
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cache_derived_entry(
    vm: &mut Vm,
    callee: ObjectId,
    g0: [u64; 2],
    g1: [u64; 2],
    direct_parent: Option<ObjectId>,
    proto: ObjectId,
    class: SlabClass,
    hops: u16,
    kind: u8,
    target: Target,
) {
    let evictions = vm.chunks.evictions();
    if evictions == u32::MAX || !is_resident_non_lazy(vm, target) {
        return;
    }
    let Some((proto_slot, proto_bits)) = inline_proto_slot(vm, callee, g0, g1, proto) else {
        return;
    };
    let proto_epoch = if hops > 1
        && let Some(direct) = direct_parent
        && direct != target.closure
    {
        super::super::super::ic::watch(vm, direct, Some(target.closure));
        let epoch = vm.fresh_global_proto_epoch_u32();
        debug_assert_ne!(epoch, u32::MAX);
        epoch
    } else {
        0
    };
    let gc_count = vm.heap.gc_count();
    let table = vm.call_cache.derived_ctors_mut();
    table[derived_slot(callee)] = DerivedCtorEntry {
        callee_raw: callee.raw(),
        code_epoch: evictions,
        gc_count,
        expected_word0: g0[0],
        proto_bits,
        proto_epoch,
        proto_slot,
        hops,
        class: class as u8,
        kind,
        target: Some(target),
    };
}

/// Records a settled explicit derived constructor so later `new` skips the miss path.
/// Unsettled or non-inline-prototype constructors stay uncached until they stabilize.
#[cold]
#[inline(never)]
pub(super) fn cache_own_derived_entry(
    vm: &mut Vm,
    callee: ObjectId,
    g0: [u64; 2],
    g1: [u64; 2],
    proto: ObjectId,
    target: Target,
) {
    cache_derived_entry(
        vm,
        callee,
        g0,
        g1,
        None,
        proto,
        SlabClass::Class4,
        0,
        KIND_OWN_DERIVED,
        target,
    );
}

/// Records a settled `super(...)` parent target and subclass slab class for `closure`.
/// Multi-hop chains watch intermediate constructors so `setPrototypeOf` invalidates them.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cache_super_entry(
    vm: &mut Vm,
    closure: ObjectId,
    g0: [u64; 2],
    g1: [u64; 2],
    direct_parent: ObjectId,
    proto: ObjectId,
    class: SlabClass,
    hops: u16,
    target: Target,
) {
    if vm.chunks.evictions() == u32::MAX || !is_resident_non_lazy(vm, target) {
        return;
    }
    let Some((proto_slot, proto_bits)) = inline_proto_slot(vm, closure, g0, g1, proto) else {
        return;
    };
    let slot = derived_slot(closure);
    let mut flat_plan = None;
    let kind = if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        SUPER_JS_DERIVED
    } else {
        match analyze_flat_super(vm, target, class) {
            Some(SuperPlanKind::Trivial) => SUPER_JS_TRIVIAL,
            Some(SuperPlanKind::Flat(plan)) if crate::vm::ic::ensure_clean_add_proto(vm, proto) => {
                flat_plan = Some(plan);
                SUPER_JS_FLAT
            }
            _ => SUPER_JS_BASE,
        }
    };
    let proto_epoch = if hops > 0 && direct_parent != target.closure {
        super::super::super::ic::watch(vm, direct_parent, Some(target.closure));
        let epoch = vm.fresh_global_proto_epoch_u32();
        debug_assert_ne!(epoch, u32::MAX);
        epoch
    } else {
        0
    };
    let evictions = vm.chunks.evictions();
    if evictions == u32::MAX {
        return;
    }
    if let Some(plan) = flat_plan {
        vm.call_cache.super_flat_mut()[slot] = plan;
    }
    let gc_count = vm.heap.gc_count();
    let table = vm.call_cache.super_ctors_mut();
    table[slot] = SuperCtorEntry {
        closure_raw: closure.raw(),
        code_epoch: evictions,
        gc_count,
        expected_word0: g0[0],
        proto_bits,
        proto_epoch,
        proto_slot,
        hops,
        class: class as u8,
        kind,
        target: Some(target),
    };
}

/// Enters a cached derived or default-derived JS constructor directly inside `run_u32`.
/// Kept out of line so non-derived `push_construct_fast_slot` keeps its small frame.
#[inline(never)]
pub(super) fn push_derived_fast_slot(vm: &mut Vm, callee: ObjectId, site: u64) -> PackedResume {
    let Some(table) = vm.call_cache.derived_ctors() else {
        return PackedResume::NONE;
    };
    let entry = &table[derived_slot(callee)];
    if entry.kind == KIND_EMPTY
        || entry.callee_raw != callee.raw()
        || entry.code_epoch != vm.chunks.evictions()
        || entry.gc_count != vm.heap.gc_count()
    {
        return PackedResume::NONE;
    }
    let raw = callee.raw() as usize;
    let cells = vm.heap.cells.as_slice();
    let Some(&g0) = cells.get(raw) else {
        return PackedResume::NONE;
    };
    if g0[0] != entry.expected_word0 {
        return PackedResume::NONE;
    }
    if entry.proto_epoch != 0 && vm.heap.shapes.global_proto_epoch_u32() != entry.proto_epoch {
        return PackedResume::NONE;
    }
    let prop_slot = usize::from(entry.proto_slot);
    let Some(cell) = cells.get(raw + 2 + (prop_slot >> 1)) else {
        return PackedResume::NONE;
    };
    if cell[prop_slot & 1] != entry.proto_bits {
        return PackedResume::NONE;
    }
    let kind = entry.kind;
    let hops = entry.hops;
    let class_raw = entry.class;
    let proto_bits = entry.proto_bits;
    let Some(target) = entry.target else {
        return PackedResume::NONE;
    };
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(vm.heap.call_limit()) {
        return PackedResume::NONE;
    }
    let Some((next_fuel, next_rem)) = builtin::next_hop_fuel(vm, u64::from(hops)) else {
        return PackedResume::NONE;
    };
    let (a, argc, resume_pc) = (site as u8, (site >> 8) as u8, (site >> 32) as u32);
    let base = caller.reg_base() as usize + usize::from(a);
    let this = if kind == KIND_DEFAULT_JS_BASE {
        let class = SlabClass::from_u8(class_raw).unwrap_or(SlabClass::Class4);
        let proto = Value(proto_bits).as_object();
        #[cfg(not(feature = "gc_zeal"))]
        let inst = vm.heap.alloc_ordinary_empty_fast(class, proto);
        #[cfg(feature = "gc_zeal")]
        let inst = vm.alloc_ordinary_empty(class, proto);
        Value::from_object(inst)
    } else {
        Value::EMPTY
    };
    let (cold_flag, cold_idx) = if kind == KIND_OWN_DERIVED {
        (0, u16::MAX)
    } else {
        let Some(cold) = new_target_cold(vm, &target, Value::from_object(callee)) else {
            return PackedResume::NONE;
        };
        cold
    };
    vm.fuel = next_fuel;
    vm.work_remainder = next_rem;
    store_reg(vm, base, this);
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
        caller.set_pc_with_upvals_len(resume_pc, super::super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: u16::from(a),
        flags: FRAME_IS_CONSTRUCT | cold_flag,
        cold_idx,
        ..Place::new(base, usize::from(argc))
    };
    let frame = push(vm, &target, place);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

/// Resolves a default derived constructor's JS parent chain, pushes it, and caches when settled.
/// Built-ins, proxies, bound functions, host objects, and non-constructors return `NONE`.
#[cold]
#[inline(never)]
pub(super) fn construct_default_derived_js_miss(
    vm: &mut Vm,
    callee: ObjectId,
    g0: [u64; 2],
    g1: [u64; 2],
    site: u64,
) -> PackedResume {
    let Some(direct_parent) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        return PackedResume::NONE;
    };
    let mut current = direct_parent;
    let mut hops = 1u16;
    let parent_target = loop {
        let Some((index, cur_chunk, cur_marks)) = closure_parts(vm, current) else {
            return PackedResume::NONE;
        };
        if cur_marks & (FLAG_DYNAMIC_CTOR | FLAG_NON_CONSTRUCTIBLE | FLAG_BOUND) != 0 {
            return PackedResume::NONE;
        }
        let ways = ctor_ways(cur_marks);
        if let Some(target) = target_cached(vm, current, index, cur_chunk, cur_marks)
            && target.entry.has(ways)
        {
            break target;
        }
        if cur_marks & FLAG_CTOR == 0 || !is_default_derived_ctor(vm, current, cur_chunk) {
            let Some(target) = find(vm, current, index, cur_chunk, cur_marks, ways) else {
                return PackedResume::NONE;
            };
            break target;
        }
        let Some(next_hops) = hops.checked_add(1) else {
            return PackedResume::NONE;
        };
        hops = next_hops;
        let Some(next_parent) = vm.heap.proto_of(current) else {
            return PackedResume::NONE;
        };
        current = next_parent;
    };
    let Some((next_fuel, next_rem)) = builtin::next_hop_fuel(vm, u64::from(hops)) else {
        return PackedResume::NONE;
    };
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    let caller_base = caller.reg_base() as usize;
    let Some(proto) = constructor_prototype_with_header(vm, callee, g0, g1) else {
        return PackedResume::NONE;
    };
    let (this, sampled, class, kind) = if parent_target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        let sampled = proto.map_or(FRAME_IS_SAMPLED, |p| instance::sampled_flag(vm, p));
        (
            Value::EMPTY,
            sampled,
            SlabClass::Class4,
            KIND_DEFAULT_JS_DERIVED,
        )
    } else {
        let (this, sampled, class) =
            instance::create_inline_with_class(vm, proto.or(vm.intrinsics.object_proto));
        (this, sampled, class, KIND_DEFAULT_JS_BASE)
    };
    let Some((cold_flag, cold_idx)) =
        new_target_cold(vm, &parent_target, Value::from_object(callee))
    else {
        return PackedResume::NONE;
    };
    if sampled == 0
        && let Some(proto_id) = proto
    {
        cache_derived_entry(
            vm,
            callee,
            g0,
            g1,
            Some(direct_parent),
            proto_id,
            class,
            hops,
            kind,
            parent_target,
        );
    }
    vm.fuel = next_fuel;
    vm.work_remainder = next_rem;
    let (a, argc, resume_pc) = (site as u8, (site >> 8) as u8, (site >> 32) as u32);
    let base = caller_base + usize::from(a);
    store_reg(vm, base, this);
    set_caller_pc(vm, resume_pc);
    let place = Place {
        ret_dst: u16::from(a),
        flags: FRAME_IS_CONSTRUCT | cold_flag | sampled,
        cold_idx,
        ..Place::new(base, usize::from(argc))
    };
    let frame = push(vm, &parent_target, place);
    PackedResume::some(Resume::at_code(vm, &frame, parent_target.code))
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn resolve_super_field(
    param_mask: u8,
    raw: u64,
    slot_idx: usize,
    regs: &[Value],
    first: usize,
    argc: u8,
) -> Value {
    if param_mask & (1u8 << slot_idx) != 0 {
        let idx = raw as u8;
        if idx <= argc {
            regs.get(first + usize::from(idx - 1))
                .copied()
                .unwrap_or(Value::UNDEFINED)
        } else {
            Value::UNDEFINED
        }
    } else {
        Value(raw)
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[cold]
#[inline(never)]
fn revalidate_super_flat_proto(vm: &mut Vm, slot: usize, proto_id: ObjectId) -> bool {
    if crate::vm::ic::ensure_clean_add_proto(vm, proto_id) {
        return true;
    }
    if let Some(table) = vm.call_cache.super_ctors_opt_mut() {
        table[slot].kind = SUPER_JS_BASE;
    }
    false
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(never)]
fn construct_super_flat(
    vm: &mut Vm,
    slot: usize,
    class: SlabClass,
    proto: Option<ObjectId>,
    first: usize,
    argc: u8,
) -> Option<ObjectId> {
    let plan = &vm.call_cache.super_flat()?[slot];
    let shape = plan.shape;
    let count = plan.count;
    let param_mask = plan.param_mask;
    let regs = vm.regs.as_slice();
    if count <= 2 {
        let v0 = resolve_super_field(param_mask, plan.fields[0], 0, regs, first, argc);
        let v1 = if count == 2 {
            resolve_super_field(param_mask, plan.fields[1], 1, regs, first, argc)
        } else {
            Value::UNDEFINED
        };
        return Some(
            vm.heap
                .alloc_ordinary_pair_fast(class, shape, proto, v0, v1),
        );
    }
    let mut vals = [Value::UNDEFINED; MAX_SUPER_FLAT_FIELDS];
    for (idx, (dst, &raw)) in vals
        .iter_mut()
        .zip(&plan.fields[..usize::from(count)])
        .enumerate()
    {
        *dst = resolve_super_field(param_mask, raw, idx, regs, first, argc);
    }
    Some(vm.heap.alloc_ordinary_flat_fast(class, shape, proto, &vals))
}

/// Pushes a cached parent constructor for `super(...)` when `new.target === closure`.
/// Skips `working_constructor`, prototype lookup, and slab-class sampling on steady calls.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn push_super_cached(
    vm: &mut Vm,
    closure: ObjectId,
    g0: [u64; 2],
    base: usize,
    dest: u16,
    first: usize,
    argc: usize,
    resume_pc: u32,
) -> PackedResume {
    let Some(table) = vm.call_cache.super_ctors() else {
        return PackedResume::NONE;
    };
    let slot = derived_slot(closure);
    let entry = &table[slot];
    if entry.kind == SUPER_EMPTY
        || entry.closure_raw != closure.raw()
        || entry.code_epoch != vm.chunks.evictions()
        || entry.gc_count != vm.heap.gc_count()
        || g0[0] != entry.expected_word0
    {
        return PackedResume::NONE;
    }
    if entry.proto_epoch != 0 && vm.heap.shapes.global_proto_epoch_u32() != entry.proto_epoch {
        return PackedResume::NONE;
    }
    let prop_slot = usize::from(entry.proto_slot);
    let Some(cell) = vm
        .heap
        .cells
        .get(closure.raw() as usize + 2 + (prop_slot >> 1))
    else {
        return PackedResume::NONE;
    };
    if cell[prop_slot & 1] != entry.proto_bits {
        return PackedResume::NONE;
    }
    let kind = entry.kind;
    let hops = entry.hops;
    let class_raw = entry.class;
    let proto_bits = entry.proto_bits;
    let Some(target) = entry.target else {
        return PackedResume::NONE;
    };
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return PackedResume::NONE;
    }
    let Some((next_fuel, next_rem)) = builtin::next_hop_fuel(vm, u64::from(hops)) else {
        return PackedResume::NONE;
    };
    let class = SlabClass::from_u8(class_raw).unwrap_or(SlabClass::Class4);
    let proto = Value(proto_bits).as_object();
    #[cfg(not(feature = "gc_zeal"))]
    if kind == SUPER_JS_FLAT
        && argc <= usize::from(u8::MAX)
        && let Some(proto_id) = proto
        && (vm.heap.shapes.is_clean_add_proto(proto_id.raw())
            || revalidate_super_flat_proto(vm, slot, proto_id))
        && let Some(inst) = construct_super_flat(vm, slot, class, Some(proto_id), first, argc as u8)
    {
        vm.fuel = next_fuel;
        vm.work_remainder = next_rem;
        let value = Value::from_object(inst);
        store_reg(vm, base, value);
        store_reg(vm, base + usize::from(dest), value);
        return PackedResume::same_frame(vm, base, resume_pc);
    }
    if kind == SUPER_JS_TRIVIAL {
        #[cfg(not(feature = "gc_zeal"))]
        let inst = vm.heap.alloc_ordinary_empty_fast(class, proto);
        #[cfg(feature = "gc_zeal")]
        let inst = vm.alloc_ordinary_empty(class, proto);
        vm.fuel = next_fuel;
        vm.work_remainder = next_rem;
        let value = Value::from_object(inst);
        store_reg(vm, base, value);
        store_reg(vm, base + usize::from(dest), value);
        return PackedResume::same_frame(vm, base, resume_pc);
    }
    let this = if kind != SUPER_JS_DERIVED {
        #[cfg(not(feature = "gc_zeal"))]
        let inst = vm.heap.alloc_ordinary_empty_fast(class, proto);
        #[cfg(feature = "gc_zeal")]
        let inst = vm.alloc_ordinary_empty(class, proto);
        Value::from_object(inst)
    } else {
        Value::EMPTY
    };
    let Some((cold_flag, cold_idx)) = new_target_cold(vm, &target, Value::from_object(closure))
    else {
        return PackedResume::NONE;
    };
    vm.fuel = next_fuel;
    vm.work_remainder = next_rem;
    set_caller_pc(vm, resume_pc);
    let top = vm.register_top();
    let place = Place {
        ret_dst: dest,
        flags: FRAME_IS_CONSTRUCT | cold_flag | FRAME_IS_SUPER,
        cold_idx,
        ..Place::new(top, argc)
    };
    let frame = push(vm, &target, place);
    vm.regs[top] = this;
    copy_ctor_args(vm, top, first, argc);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[cfg(test)]
#[path = "derived_tests.rs"]
mod tests;
