// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `instanceof` with a function that has nothing unusual about it, so that only the walk up the
//! prototype chain is left. Everything else goes to `ops::instance_of`.

use alloc::boxed::Box;

use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_HAS_INSTANCE;
use crate::compiler::bytecode::entry::TrivialTag;
use crate::compiler::bytecode::{Entry, Opcode, RETURN_UNDEFINED, decode_a, decode_bx, decode_op};
use crate::heap::{ObjHeader, ObjectKind, SlabClass};
#[cfg(not(target_arch = "wasm32"))]
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, ShapeId, TAG_OBJECT, Value};

use super::Vm;
#[cfg(not(target_arch = "wasm32"))]
use super::dispatch_cold::CompareVerdict;
use super::call::{PairPtr, Target, closure_flags, fast_prototype};
use super::call_cold::BOUND_CHUNK_FLAG;
use super::property::read_own_slot;

mod flat_ctor;
pub(super) use flat_ctor::try_construct_flat_slot;

const HANDLER: Atom = Atom::from_symbol(SYMBOL_HAS_INSTANCE);
const REMEMBERED: usize = 64;
const FIELD_INIT_TARGETS: usize = 64;
const CTOR_CACHE_ENTRIES: usize = 64;
const INSTANCE_OF_ENTRIES: usize = 32;
const DICT_PROTO_SLOTS: usize = 32;
const RESOLVED_SLOW: u32 = 0;
const RESOLVED_FALSE: u32 = u32::MAX;
const RESOLVED_MISS: u32 = u32::MAX - 1;
const ENTRY_DICT_BIT: u32 = 1 << 31;
const CTOR_DICT_BIT: u32 = 1 << 31;
const CTOR_OVERFLOW_BIT: u32 = 1 << 22;
pub(super) const CTOR_KIND_NATIVE_BASE: u8 = 5;
pub(super) const CTOR_KIND_ARRAY: u8 = 5;
pub(super) const CTOR_KIND_MAP: u8 = 6;
pub(super) const CTOR_KIND_SET: u8 = 7;
pub(super) const CTOR_KIND_ERROR: u8 = 8;
pub(super) const CTOR_KIND_OBJECT: u8 = 9;
pub(super) const CTOR_MULTI_HOP_BIT: u32 = 1 << 23;
pub(super) const CTOR_TRIVIAL_BIT: u32 = 1 << 21;
pub(super) const CTOR_FLAT_BIT: u32 = 1 << 20;

/// Cached constructor layout for plain `instanceof` without setting `FLAG_IS_PROTO` on it.
/// Non-dict entries guard `g0[1] >> 32` in `dict_layout` and precompute `proto_granule`.
#[repr(C)]
#[derive(Clone, Copy)]
struct InstanceOfEntry {
    key: u64,
    word0: u64,
    epoch_aux: u64,
    dict_layout: u32,
    proto_granule: u32,
}

impl InstanceOfEntry {
    const EMPTY: Self = Self {
        key: 0,
        word0: 0,
        epoch_aux: 0,
        dict_layout: 0,
        proto_granule: 0,
    };
}

/// A shape and the slot of a fixed property on it. Shapes never change and are never
/// freed, so what is remembered here stays true for every object with that shape.
#[derive(Clone, Copy)]
struct Known {
    shape: ShapeId,
    slot: u16,
}

/// Pre-resolved field initializer target for one class constructor.
/// Stamped with `gc_count` and `code_epoch` so freed IDs and evicted chunks never hit.
#[derive(Clone, Copy)]
struct FieldInitEntry {
    constructor: u32,
    code_epoch: u32,
    gc_count: u64,
    target: Option<Target>,
}

impl FieldInitEntry {
    const EMPTY: Self = Self {
        constructor: 0,
        code_epoch: 0,
        gc_count: 0,
        target: None,
    };
}

/// Pre-resolved constructor layout for settled non-derived `new Foo(...)` calls.
/// Packed into 64-bit words so wasm32 validates and loads frame fields with minimal spills.
#[repr(C)]
#[derive(Clone, Copy)]
struct CtorEntry {
    callee_code: u64,
    gc_count: u64,
    proto_bits: u64,
    shape_slot_class: u64,
    entry: Entry,
    body_code: PairPtr,
    upvals: PairPtr,
    chunk_dict: u64,
}

const _: () = crate::platform::assert_size_32::<CtorEntry>(64);

impl CtorEntry {
    const EMPTY: Self = Self {
        callee_code: 0,
        gc_count: 0,
        proto_bits: 0,
        shape_slot_class: 0,
        entry: Entry::from_raw(0),
        body_code: PairPtr::EMPTY,
        upvals: PairPtr::EMPTY,
        chunk_dict: 0,
    };
}

/// Functions and class prototypes share a few shapes, so small fixed tables cover most
/// lookups without per-site memory or per-closure fields.
pub(crate) struct ConstructorShapes {
    prototypes: [Known; REMEMBERED],
    field_inits: [Known; REMEMBERED],
    field_init_targets: Option<Box<[FieldInitEntry; FIELD_INIT_TARGETS]>>,
    ctor_cache: Option<Box<[CtorEntry; CTOR_CACHE_ENTRIES]>>,
    flat_ctors: Option<Box<[flat_ctor::FlatCtorPlan; CTOR_CACHE_ENTRIES]>>,
    native_proto_shape: Option<ShapeId>,
    closure_proto_shape: Option<ShapeId>,
    fn_proto_shape: Option<ShapeId>,
    class_ctor_shape: Option<ShapeId>,
    instance_of: [InstanceOfEntry; INSTANCE_OF_ENTRIES],
    dict_prototypes: [u16; DICT_PROTO_SLOTS],
}

impl Clone for ConstructorShapes {
    fn clone(&self) -> Self {
        Self {
            prototypes: self.prototypes,
            field_inits: self.field_inits,
            field_init_targets: None,
            ctor_cache: None,
            flat_ctors: None,
            native_proto_shape: self.native_proto_shape,
            closure_proto_shape: self.closure_proto_shape,
            fn_proto_shape: self.fn_proto_shape,
            class_ctor_shape: self.class_ctor_shape,
            instance_of: [InstanceOfEntry::EMPTY; INSTANCE_OF_ENTRIES],
            dict_prototypes: [0; DICT_PROTO_SLOTS],
        }
    }
}

impl Default for ConstructorShapes {
    fn default() -> Self {
        let empty = [Known {
            shape: ShapeId(u32::MAX),
            slot: 0,
        }; REMEMBERED];
        Self {
            prototypes: empty,
            field_inits: empty,
            field_init_targets: None,
            ctor_cache: None,
            flat_ctors: None,
            native_proto_shape: None,
            closure_proto_shape: None,
            fn_proto_shape: None,
            class_ctor_shape: None,
            instance_of: [InstanceOfEntry::EMPTY; INSTANCE_OF_ENTRIES],
            dict_prototypes: [0; DICT_PROTO_SLOTS],
        }
    }
}

#[inline(always)]
fn field_init_slot(id: ObjectId) -> usize {
    (id.raw().wrapping_mul(0x9E37_79B1) >> 26) as usize
}

#[inline(always)]
fn ctor_cache_slot(id: ObjectId) -> usize {
    (id.raw().wrapping_mul(0x9E37_79B1) >> 26) as usize
}

/// Returns the immortal `{ prototype }` shape for lightweight native constructor shims.
/// Caching it avoids repeating shape-table lookups on every built-in subclass call.
pub(super) fn native_proto_shape(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.constructor_shapes.native_proto_shape {
        return shape;
    }
    let shape = vm.heap.shapes.transition_engine(
        ShapeId::EMPTY,
        Atom::PROTOTYPE,
        crate::shape::PropertyFlags::NONE,
    );
    vm.constructor_shapes.native_proto_shape = Some(shape);
    shape
}

/// Returns the immortal `(length, name, prototype)` shape for plain JS functions.
/// Caching it lets `fn.prototype = v` skip three shape lookups and a throwaway object.
pub(super) fn closure_proto_shape(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.constructor_shapes.closure_proto_shape {
        return shape;
    }
    let cfg = crate::shape::PropertyFlags::CONFIGURABLE;
    let s1 = vm
        .heap
        .shapes
        .transition_engine(ShapeId::EMPTY, Atom::LENGTH, cfg);
    let s2 = vm.heap.shapes.transition_engine(s1, Atom::NAME, cfg);
    let s3 = vm.heap.shapes.transition_engine(
        s2,
        Atom::PROTOTYPE,
        crate::shape::PropertyFlags::WRITABLE,
    );
    vm.constructor_shapes.closure_proto_shape = Some(s3);
    s3
}

pub(crate) fn fn_proto_shape(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.constructor_shapes.fn_proto_shape {
        return shape;
    }
    let flags =
        crate::shape::PropertyFlags::WRITABLE.union(crate::shape::PropertyFlags::CONFIGURABLE);
    let shape = vm
        .heap
        .shapes
        .transition_engine(ShapeId::EMPTY, Atom::CONSTRUCTOR, flags);
    vm.constructor_shapes.fn_proto_shape = Some(shape);
    shape
}

pub(crate) fn class_ctor_shape(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.constructor_shapes.class_ctor_shape {
        return shape;
    }
    let cfg = crate::shape::PropertyFlags::CONFIGURABLE;
    let s1 = vm
        .heap
        .shapes
        .transition_engine(ShapeId::EMPTY, Atom::LENGTH, cfg);
    let s2 = vm.heap.shapes.transition_engine(s1, Atom::NAME, cfg);
    let s3 =
        vm.heap
            .shapes
            .transition_engine(s2, Atom::PROTOTYPE, crate::shape::PropertyFlags::NONE);
    vm.constructor_shapes.class_ctor_shape = Some(s3);
    s3
}

#[inline(always)]
fn instance_of_slot(bits: u64) -> usize {
    ((bits as u32).wrapping_mul(0x9E37_79B1) >> 27) as usize
}

/// Returns the cached field initializer target when the constructor ID, GC count,
/// and chunk eviction epoch still match.
#[inline(always)]
pub(super) fn cached_field_init_target(vm: &Vm, constructor: ObjectId) -> Option<Target> {
    let table = vm.constructor_shapes.field_init_targets.as_deref()?;
    let entry = table[field_init_slot(constructor)];
    if entry.constructor == constructor.raw()
        && entry.gc_count == vm.heap.gc_count()
        && entry.code_epoch == vm.chunks.evictions()
    {
        return entry.target;
    }
    None
}

/// Records a resident plain field initializer target for `constructor` in the lazy
/// direct-mapped table, avoiding heap allocation on VMs without class fields.
#[cold]
#[inline(never)]
pub(super) fn cache_field_init_target(vm: &mut Vm, constructor: ObjectId, target: Target) {
    let gc_count = vm.heap.gc_count();
    let code_epoch = vm.chunks.evictions();
    if code_epoch == u32::MAX {
        return;
    }
    let table = vm
        .constructor_shapes
        .field_init_targets
        .get_or_insert_with(|| Box::new([FieldInitEntry::EMPTY; FIELD_INIT_TARGETS]));
    table[field_init_slot(constructor)] = FieldInitEntry {
        constructor: constructor.raw(),
        code_epoch,
        gc_count,
        target: Some(target),
    };
}

/// Validates a cached constructor entry without loading frame fields across allocation.
/// Returns `(cache_slot, proto_bits, slot_class)` only when ID, epochs, and prototype match.
#[inline(always)]
pub(super) fn cached_ctor_slot(vm: &Vm, callee: ObjectId) -> Option<(usize, u64, u32)> {
    let table = vm.constructor_shapes.ctor_cache.as_deref()?;
    let slot = ctor_cache_slot(callee);
    let entry = &table[slot];
    let key = u64::from(callee.raw()) | (u64::from(vm.chunks.evictions()) << 32);
    if entry.callee_code != key || entry.gc_count != vm.heap.gc_count() {
        return None;
    }
    let shape_slot_class = entry.shape_slot_class;
    let proto_bits = entry.proto_bits;
    let cells = vm.heap.cells.as_slice();
    let raw = callee.raw() as usize;
    let g0 = *cells.get(raw)?;
    if g0[0] as u32 != shape_slot_class as u32 {
        return None;
    }
    let slot_class = (shape_slot_class >> 32) as u32;
    let tag = ((slot_class >> 24) & 0x7F) as u8;
    if tag >= CTOR_KIND_NATIVE_BASE {
        if g0[0] != entry.entry.raw() {
            return None;
        }
        if slot_class & CTOR_MULTI_HOP_BIT != 0
            && vm.heap.shapes.global_proto_epoch_u32() != entry.chunk_dict as u32
        {
            return None;
        }
    }
    if slot_class & (CTOR_DICT_BIT | CTOR_OVERFLOW_BIT) == 0 {
        let prop_slot = (slot_class & 0xFFFF) as usize;
        let cell = cells.get(raw + 2 + (prop_slot >> 1))?;
        return (cell[prop_slot & 1] == proto_bits).then_some((slot, proto_bits, slot_class));
    }
    if slot_class & CTOR_OVERFLOW_BIT != 0 {
        let aux = (g0[1] >> 32) as u32;
        let ov = (slot_class & 0xFFFF) as usize;
        let cell = (aux != 0)
            .then(|| cells.get((aux >> 4) as usize + (ov >> 1)))
            .flatten()?;
        return (cell[ov & 1] == proto_bits).then_some((slot, proto_bits, slot_class));
    }
    let dict_layout = (entry.chunk_dict >> 32) as u32;
    dict_ctor_proto_matches(vm, g0[1], dict_layout, slot_class & 0xFFFF, proto_bits)
        .then_some((slot, proto_bits, slot_class))
}

/// Reads the cached call target after instance allocation so its fields stay out of
/// live registers across `alloc_ordinary_empty_fast`.
#[inline(always)]
pub(super) fn ctor_cache_target(
    vm: &Vm,
    slot: usize,
) -> Option<(ChunkId, Entry, usize, usize, usize, u32)> {
    let table = vm.constructor_shapes.ctor_cache.as_deref()?;
    let entry = &table[slot];
    let chunk = core::num::NonZeroU32::new(entry.chunk_dict as u32).map(ChunkId::new)?;
    Some((
        chunk,
        entry.entry,
        entry.body_code.lo(),
        entry.body_code.hi(),
        entry.upvals.lo(),
        entry.upvals.hi() as u32,
    ))
}

/// Reads the cached hop count for a multi-hop built-in subclass entry.
/// Single-hop entries always charge one hop and never read this field.
#[inline(always)]
pub(super) fn ctor_cache_hops(vm: &Vm, slot: usize) -> u64 {
    vm.constructor_shapes
        .ctor_cache
        .as_deref()
        .map_or(1, |table| table[slot].body_code.lo() as u64)
}

#[cold]
#[inline(never)]
fn dict_ctor_proto_matches(
    vm: &Vm,
    word1: u64,
    dict_layout: u32,
    pos: u32,
    proto_bits: u64,
) -> bool {
    let Some(dict) = vm.heap.dicts.get_raw((word1 >> 32) as u32) else {
        return false;
    };
    dict.layout_epoch() == dict_layout
        && dict
            .slots()
            .get(pos as usize)
            .is_some_and(|slot| slot.value.to_bits() == proto_bits)
}

/// Clears all cached constructor layouts on prototype-epoch or code-cache invalidation.
/// Entries rebuild lazily; `flat_ctors` stays guarded by `ctor_cache` and `evictions`.
pub(crate) fn clear_ctor_cache(vm: &mut Vm) {
    if let Some(table) = vm.constructor_shapes.ctor_cache.as_deref_mut() {
        table.fill(CtorEntry::EMPTY);
    }
}

/// Clears cached constructor layouts targeting `proto` after its slab class grows.
/// Unrelated constructors keep their entries; `flat_ctors` stays guarded by `ctor_cache`.
#[cold]
#[inline(never)]
pub(crate) fn clear_ctor_cache_for_proto(vm: &mut Vm, proto: ObjectId) {
    let Some(table) = vm.constructor_shapes.ctor_cache.as_deref_mut() else {
        return;
    };
    for entry in table.iter_mut() {
        if Value(entry.proto_bits).as_object() == Some(proto) {
            *entry = CtorEntry::EMPTY;
        }
    }
}

/// Clears prototype-epoch-guarded `instanceof` and constructor entries on epoch reset.
/// Both tables refill lazily on the next lookup miss with fresh epoch stamps.
#[cold]
#[inline(never)]
pub(crate) fn clear_proto_caches(vm: &mut Vm) {
    vm.constructor_shapes.instance_of = [InstanceOfEntry::EMPTY; INSTANCE_OF_ENTRIES];
    clear_ctor_cache(vm);
}

/// Clears constructor and field-initializer tables holding raw code pointers.
/// Entries rebuild lazily on the next `new` miss after code is swapped out.
#[cold]
#[inline(never)]
pub(crate) fn clear_code_caches(vm: &mut Vm) {
    clear_ctor_cache(vm);
    if let Some(table) = vm.constructor_shapes.field_init_targets.as_deref_mut() {
        table.fill(FieldInitEntry::EMPTY);
    }
}

fn ctor_proto_slot(vm: &Vm, callee: ObjectId, proto: ObjectId) -> Option<(u32, u32, u32, u64)> {
    let raw = callee.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(raw..raw + 2) else {
        return None;
    };
    let shape = ShapeId(g0[0] as u32);
    if shape.is_dynamic() {
        let slot = vm.heap.shapes.lookup(shape, Atom::PROTOTYPE)?;
        if slot.flags.is_accessor() {
            return None;
        }
        let inline_cap = ((g1[1] >> 24) & 0xFF) as u16;
        if slot.offset < inline_cap {
            let cell = vm.heap.cells.get(raw + 2 + ((slot.offset >> 1) as usize))?;
            let bits = cell[(slot.offset & 1) as usize];
            if Value(bits).as_object() != Some(proto) {
                return None;
            }
            return Some((shape.0, u32::from(slot.offset), 0, bits));
        }
        let ov = slot.offset - inline_cap;
        let bits = vm.heap.outside_value(callee, u32::from(ov))?.to_bits();
        if Value(bits).as_object() != Some(proto) {
            return None;
        }
        Some((shape.0, CTOR_OVERFLOW_BIT | u32::from(ov), 0, bits))
    } else if shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw((g0[1] >> 32) as u32)?;
        let pos = dict.position(Atom::PROTOTYPE)?;
        if pos > 0xFFFF {
            return None;
        }
        let slot = dict.slots()[pos];
        if slot.flags.is_accessor() || slot.value.as_object() != Some(proto) {
            return None;
        }
        Some((
            ShapeId::DICT.0,
            CTOR_DICT_BIT | (pos as u32),
            dict.layout_epoch(),
            slot.value.to_bits(),
        ))
    } else {
        None
    }
}

// True when a settled non-derived constructor always returns `this` without side effects,
// so `new` can hand back the allocated instance directly without pushing a call frame.
fn is_trivial_ctor(vm: &Vm, chunk: ChunkId, entry: Entry) -> bool {
    if entry.has(Entry::CONSTRUCTS_DERIVED) {
        return false;
    }
    if matches!(
        TrivialTag::from_raw(entry.trivial_tag()),
        TrivialTag::Prim | TrivialTag::Smi | TrivialTag::ConstIdx
    ) {
        return true;
    }
    vm.chunks
        .get(chunk)
        .and_then(|c| c.as_resident())
        .and_then(|body| body.code.first().copied())
        .is_some_and(|word| {
            decode_op(word) == Opcode::Return
                && (decode_bx(word) == RETURN_UNDEFINED
                    || (decode_bx(word) == 0 && decode_a(word) == 0))
        })
}

/// Caches a settled constructor layout after the miss path resolved its prototype and class.
/// Returns without caching when the prototype does not live in a plain inline slot or dict.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cache_ctor_entry(
    vm: &mut Vm,
    callee: ObjectId,
    proto: ObjectId,
    class: SlabClass,
    chunk: ChunkId,
    entry: Entry,
    body: usize,
    code: usize,
    upvals: usize,
    upvals_len: u32,
) {
    let evictions = vm.chunks.evictions();
    if evictions == u32::MAX {
        return;
    }
    let Some((callee_shape, slot_bits, dict_layout, proto_bits)) =
        ctor_proto_slot(vm, callee, proto)
    else {
        return;
    };
    let cache_slot = ctor_cache_slot(callee);
    let extra_bits = if is_trivial_ctor(vm, chunk, entry) {
        CTOR_TRIVIAL_BIT
    } else if flat_ctor::prepare_flat_ctor(vm, cache_slot, proto, chunk, entry, class, evictions) {
        CTOR_FLAT_BIT
    } else {
        0
    };
    let slot_class = slot_bits | extra_bits | (u32::from(class as u8) << 24);
    let gc_count = vm.heap.gc_count();
    let key = u64::from(callee.raw()) | (u64::from(evictions) << 32);
    let table = vm
        .constructor_shapes
        .ctor_cache
        .get_or_insert_with(|| Box::new([CtorEntry::EMPTY; CTOR_CACHE_ENTRIES]));
    table[cache_slot] = CtorEntry {
        callee_code: key,
        gc_count,
        proto_bits,
        shape_slot_class: u64::from(callee_shape) | (u64::from(slot_class) << 32),
        entry,
        body_code: PairPtr::new(body, code),
        upvals: PairPtr::new(upvals, upvals_len as usize),
        chunk_dict: u64::from(chunk.0.get()) | (u64::from(dict_layout) << 32),
    };
}

/// Caches a default derived subclass of an intrinsic built-in in `CtorCache`.
/// Single-hop entries check `g0[0]` directly; multi-hop entries also watch parents.
#[cold]
#[inline(never)]
pub(super) fn cache_builtin_ctor_entry(
    vm: &mut Vm,
    callee: ObjectId,
    direct_parent: ObjectId,
    native_ctor: ObjectId,
    proto: ObjectId,
    tag: u8,
    hops: u32,
) {
    if vm.chunks.evictions() == u32::MAX {
        return;
    }
    let Some((callee_shape, slot_bits, dict_layout, proto_bits)) =
        ctor_proto_slot(vm, callee, proto)
    else {
        return;
    };
    let (multi_bit, epoch) = if direct_parent != native_ctor {
        super::ic::watch(vm, direct_parent, Some(native_ctor));
        let epoch = vm.fresh_global_proto_epoch_u32();
        debug_assert_ne!(epoch, u32::MAX);
        (CTOR_MULTI_HOP_BIT, epoch)
    } else {
        (0, 0)
    };
    let slot_class = slot_bits | multi_bit | (u32::from(tag) << 24);
    let gc_count = vm.heap.gc_count();
    let key = u64::from(callee.raw()) | (u64::from(vm.chunks.evictions()) << 32);
    let table = vm
        .constructor_shapes
        .ctor_cache
        .get_or_insert_with(|| Box::new([CtorEntry::EMPTY; CTOR_CACHE_ENTRIES]));
    table[ctor_cache_slot(callee)] = CtorEntry {
        callee_code: key,
        gc_count,
        proto_bits,
        shape_slot_class: u64::from(callee_shape) | (u64::from(slot_class) << 32),
        entry: Entry::from_raw(u64::from(callee_shape) | (u64::from(direct_parent.raw()) << 32)),
        body_code: PairPtr::new(hops as usize, 0),
        upvals: PairPtr::EMPTY,
        chunk_dict: u64::from(epoch) | (u64::from(dict_layout) << 32),
    };
}

/// Checks cached non-dict constructors for primitive or 1-2 hop chains inside `run_u32`.
/// Misses, dict constructors, proxies, hosts, and deeper chains return `None` for the slow path.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub(super) fn instance_of_inline(vm: &Vm, value: Value, constructor: Value) -> Option<bool> {
    let key = constructor.0 ^ TAG_OBJECT;
    let slot = instance_of_slot(key);
    let entry = &vm.constructor_shapes.instance_of[slot];
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    let epoch_aux = entry.epoch_aux;
    if entry.key != key || (epoch_aux >> 32) as u32 != epoch {
        return None;
    }
    let aux = epoch_aux as u32;
    if aux & ENTRY_DICT_BIT != 0 {
        return None;
    }
    let cells = vm.heap.cells.as_slice();
    let g0 = cells.get(key as usize)?;
    if g0[0] != entry.word0 || (g0[1] >> 32) as u32 != entry.dict_layout {
        return None;
    }
    if !value.is_object() {
        return Some(false);
    }
    let proto_cell = cells.get(entry.proto_granule as usize)?;
    let proto_val = Value(proto_cell[(aux & 1) as usize]);
    if !proto_val.is_object() {
        return None;
    }
    let proto = proto_val.0 as u32;
    if proto == 0 {
        return None;
    }
    let pair = cells
        .get(value.0 as u32 as usize..)
        .and_then(|s| s.first_chunk::<2>())?;
    let kind = ((pair[1][1] >> 16) & 0xFF) as u8;
    if kind == ObjectKind::Host as u8 || kind == ObjectKind::Proxy as u8 {
        return None;
    }
    let next = (pair[0][0] >> 32) as u32;
    if next == proto {
        return Some(true);
    }
    if next == 0 {
        return Some(false);
    }
    let pair = cells
        .get(next as usize..)
        .and_then(|s| s.first_chunk::<2>())?;
    let kind = ((pair[1][1] >> 16) & 0xFF) as u8;
    if kind == ObjectKind::Host as u8 || kind == ObjectKind::Proxy as u8 {
        return None;
    }
    let next = (pair[0][0] >> 32) as u32;
    if next == proto {
        return Some(true);
    }
    if next == 0 {
        return Some(false);
    }
    None
}

/// Cold fallback for `InstanceOfJmp` when `instance_of_inline` misses or needs page code.
/// Keeps cache refill, deep prototype walks, and `JsError` paths out of `run_u32`.
#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
pub(super) fn instance_of_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    left: Value,
    right: Value,
    pc: u32,
) -> CompareVerdict {
    if let Some(result) = instance_of_function(vm, left, right) {
        return CompareVerdict::Bool(result);
    }
    match super::ops::instance_of(vm, host, left, right) {
        Ok(result) => CompareVerdict::Bool(result),
        Err(error) => match super::exception::raise_error(vm, pc, error) {
            super::OpResult::Caught => CompareVerdict::Caught,
            _ => CompareVerdict::Unhandled,
        },
    }
}

/// Answers `value instanceof constructor`, or returns `None` when that could run code of the
/// page or throw. Nothing has been observable until then, so the full check can start over.
#[inline(never)]
pub(super) fn instance_of_function(vm: &mut Vm, value: Value, constructor: Value) -> Option<bool> {
    let key = constructor.0 ^ TAG_OBJECT;
    let slot = instance_of_slot(key);
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    let entry = &vm.constructor_shapes.instance_of[slot];
    let epoch_aux = entry.epoch_aux;
    let mut prototype = RESOLVED_MISS;
    if entry.key == key && (epoch_aux >> 32) as u32 == epoch {
        prototype = cached_prototype(vm, value, key as usize, entry, epoch_aux as u32);
    }
    if prototype == RESOLVED_MISS {
        prototype = resolve_instance_of(vm, value, constructor, slot);
    }
    if prototype == RESOLVED_SLOW {
        return None;
    }
    if prototype == RESOLVED_FALSE {
        return Some(false);
    }
    let Some(obj) = value.as_object() else {
        return Some(false);
    };
    walk_prototype_chain(vm.heap.cells.as_slice(), obj.raw(), prototype)
}

#[inline(always)]
fn cached_prototype(
    vm: &Vm,
    value: Value,
    id_raw: usize,
    entry: &InstanceOfEntry,
    aux: u32,
) -> u32 {
    let cells = vm.heap.cells.as_slice();
    let Some(g0) = cells.get(id_raw) else {
        return RESOLVED_MISS;
    };
    if g0[0] != entry.word0 {
        return RESOLVED_MISS;
    }
    if aux & ENTRY_DICT_BIT == 0 {
        if (g0[1] >> 32) as u32 != entry.dict_layout {
            return RESOLVED_MISS;
        }
        if !value.is_object() {
            return RESOLVED_FALSE;
        }
        let Some(cell) = cells.get(entry.proto_granule as usize) else {
            return RESOLVED_MISS;
        };
        return Value(cell[(aux & 1) as usize])
            .as_object()
            .map_or(RESOLVED_SLOW, ObjectId::raw);
    }
    let Some(dict) = vm.heap.dicts.get_raw((g0[1] >> 32) as u32) else {
        return RESOLVED_MISS;
    };
    if dict.layout_epoch() != entry.dict_layout {
        return RESOLVED_MISS;
    }
    if !value.is_object() {
        return RESOLVED_FALSE;
    }
    let Some(slot_entry) = dict.slots().get((aux & !ENTRY_DICT_BIT) as usize) else {
        return RESOLVED_MISS;
    };
    slot_entry
        .value
        .as_object()
        .map_or(RESOLVED_SLOW, ObjectId::raw)
}

#[inline(always)]
fn walk_prototype_chain(cells: &[[u64; 2]], mut current: u32, prototype: u32) -> Option<bool> {
    loop {
        let pair = cells
            .get(current as usize..)
            .and_then(|s| s.first_chunk::<2>())?;
        let kind = ((pair[1][1] >> 16) & 0xFF) as u8;
        if kind == ObjectKind::Host as u8 || kind == ObjectKind::Proxy as u8 {
            return None;
        }
        let next = (pair[0][0] >> 32) as u32;
        if next == prototype {
            return Some(true);
        }
        if next == 0 {
            return Some(false);
        }
        current = next;
    }
}

#[inline]
fn prototype_slot_of(vm: &mut Vm, shape: ShapeId) -> Option<u16> {
    let known = vm.constructor_shapes.prototypes[shape.0 as usize & (REMEMBERED - 1)];
    if known.shape == shape {
        return Some(known.slot);
    }
    remember(vm, shape)
}

#[cold]
#[inline(never)]
fn resolve_instance_of(vm: &mut Vm, value: Value, constructor: Value, slot: usize) -> u32 {
    let Some(id) = constructor.as_object() else {
        return RESOLVED_SLOW;
    };
    let header = vm.heap.header(id);
    if !matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn) {
        return RESOLVED_SLOW;
    }
    // A bound function stands for its target, even after a page gave it a `prototype` and so
    // the same shape as an ordinary function.
    if header.kind == ObjectKind::Closure
        && closure_flags(vm, header).is_none_or(|flags| flags.has(BOUND_CHUNK_FLAG))
    {
        return RESOLVED_SLOW;
    }
    let (prototype, cache_aux, dict_layout, proto_granule) = if header.shape == ShapeId::DICT {
        let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
            return RESOLVED_SLOW;
        };
        let Some(pos) = dict.position(Atom::PROTOTYPE) else {
            return RESOLVED_SLOW;
        };
        let entry = dict.slots()[pos];
        if entry.flags.is_accessor() || dict.contains_key(HANDLER) {
            return RESOLVED_SLOW;
        }
        let aux = (pos < ENTRY_DICT_BIT as usize).then_some(ENTRY_DICT_BIT | pos as u32);
        (entry.value, aux, dict.layout_epoch(), 0)
    } else {
        let Some(prop_slot) = prototype_slot_of(vm, header.shape) else {
            return RESOLVED_SLOW;
        };
        let proto_val = read_own_slot(vm, id, header, prop_slot);
        let inline_cap = u16::from(header.inline_cap);
        let buf_aux = header.aux;
        let (aux, proto_granule) = if prop_slot < inline_cap {
            (
                Some(u32::from(prop_slot)),
                id.raw().wrapping_add(2 + u32::from(prop_slot >> 1)),
            )
        } else if buf_aux != 0 {
            let ov = u32::from(prop_slot - inline_cap);
            (Some(ov), (buf_aux >> 4).wrapping_add(ov >> 1))
        } else {
            (None, 0)
        };
        (proto_val, aux, buf_aux, proto_granule)
    };
    // Nothing can replace `Function.prototype[Symbol.hasInstance]`, but a parent class can
    // define its own at any time.
    let mut parent = header.proto;
    while parent != vm.intrinsics.function_proto {
        let Some(parent_id) = parent else {
            return RESOLVED_SLOW;
        };
        let parent_header = vm.heap.header(parent_id);
        if own_prototype(vm, parent_id, parent_header).is_none() {
            return RESOLVED_SLOW;
        }
        parent = parent_header.proto;
    }
    // Watch only prototypes strictly above `id` so writes to `id` itself never bump
    // `global_proto_epoch` or invalidate unrelated prototype caches.
    if header.proto != vm.intrinsics.function_proto
        && let Some(parent_id) = header.proto
    {
        super::ic::watch(vm, parent_id, vm.intrinsics.function_proto);
    }
    if let Some(aux) = cache_aux {
        let word0 = vm.heap.get_word(id.raw(), 0);
        let epoch = vm.fresh_global_proto_epoch_u32();
        debug_assert_ne!(epoch, u32::MAX);
        vm.constructor_shapes.instance_of[slot] = InstanceOfEntry {
            key: constructor.0 ^ TAG_OBJECT,
            word0,
            epoch_aux: (u64::from(epoch) << 32) | u64::from(aux),
            dict_layout,
            proto_granule,
        };
    }
    let Some(proto_id) = prototype.as_object() else {
        return if value.is_object() {
            RESOLVED_SLOW
        } else {
            RESOLVED_FALSE
        };
    };
    debug_assert!(proto_id.raw() < RESOLVED_MISS);
    proto_id.raw()
}

/// Reads `prototype` from a function without a `Symbol.hasInstance` of its own. Classes and
/// built-in constructors are dictionaries, which can change without a sign, so those are asked.
#[inline]
fn own_prototype(vm: &mut Vm, id: ObjectId, header: ObjHeader) -> Option<Value> {
    if !matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn) {
        return None;
    }
    if header.shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        let entry = dict.get(Atom::PROTOTYPE)?;
        let ordinary = !entry.flags.is_accessor() && !dict.contains_key(HANDLER);
        return ordinary.then_some(entry.value);
    }
    let slot = prototype_slot_of(vm, header.shape)?;
    Some(read_own_slot(vm, id, header, slot))
}

/// Reads the prototype that `new` gives an instance, which is `Some(None)` when `prototype` is
/// not an object. `None` means that reading it could run code of the page.
#[inline(always)]
pub(crate) fn constructor_prototype(vm: &mut Vm, id: ObjectId) -> Option<Option<ObjectId>> {
    let raw = id.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(raw..raw + 2)? else {
        return None;
    };
    constructor_prototype_with_header(vm, id, g0, g1)
}

/// Reads own `prototype` from a pre-fetched two-granule header, caching dynamic shapes
/// and verifying dictionary slot indices live by atom and flags without `FLAG_IS_PROTO`.
#[inline(always)]
pub(crate) fn constructor_prototype_with_header(
    vm: &mut Vm,
    id: ObjectId,
    g0: [u64; 2],
    g1: [u64; 2],
) -> Option<Option<ObjectId>> {
    let shape = ShapeId(g0[0] as u32);
    let known = vm.constructor_shapes.prototypes[shape.0 as usize & (REMEMBERED - 1)];
    if known.shape == shape {
        let inline_cap = ((g1[1] >> 24) & 0xFF) as u16;
        if known.slot < inline_cap {
            let cell = vm
                .heap
                .cells
                .get(id.raw() as usize + 2 + ((known.slot >> 1) as usize))?;
            return Some(Value(cell[(known.slot & 1) as usize]).as_object());
        }
        return Some(read_outside_prototype(vm, id, known.slot - inline_cap));
    }
    if shape == ShapeId::DICT {
        let idx = instance_of_slot(u64::from(id.raw()));
        let pos = usize::from(vm.constructor_shapes.dict_prototypes[idx]);
        if let Some(dict) = vm.heap.dicts.get_raw((g0[1] >> 32) as u32)
            && let Some(entry) = dict.slots().get(pos)
            && entry.atom == Atom::PROTOTYPE
            && !entry.flags.is_accessor()
        {
            return Some(entry.value.as_object());
        }
    }
    constructor_prototype_slow(vm, id, shape)
}

#[cold]
#[inline(never)]
fn read_outside_prototype(vm: &Vm, id: ObjectId, index: u16) -> Option<ObjectId> {
    vm.heap
        .outside_value(id, u32::from(index))
        .unwrap_or(Value::UNDEFINED)
        .as_object()
}

#[cold]
#[inline(never)]
fn constructor_prototype_slow(
    vm: &mut Vm,
    id: ObjectId,
    shape: ShapeId,
) -> Option<Option<ObjectId>> {
    if shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(vm.heap.header(id).aux)?;
        let pos = dict.position(Atom::PROTOTYPE)?;
        let entry = dict.slots()[pos];
        if entry.flags.is_accessor() {
            return None;
        }
        if let Ok(pos16) = u16::try_from(pos) {
            let slot = instance_of_slot(u64::from(id.raw()));
            vm.constructor_shapes.dict_prototypes[slot] = pos16;
        }
        return Some(entry.value.as_object());
    }
    let found = fast_prototype(vm, id, Atom::PROTOTYPE)?;
    let _ = remember(vm, shape);
    Some(found)
}

#[cold]
fn remember(vm: &mut Vm, shape: ShapeId) -> Option<u16> {
    if !shape.is_dynamic() {
        return None;
    }
    let slot = vm.heap.shapes.lookup(shape, Atom::PROTOTYPE)?;
    if slot.flags.is_accessor() || vm.heap.shapes.lookup(shape, HANDLER).is_some() {
        return None;
    }
    vm.constructor_shapes.prototypes[shape.0 as usize & (REMEMBERED - 1)] = Known {
        shape,
        slot: slot.offset,
    };
    Some(slot.offset)
}

/// Reads the hidden field initializer of a class prototype, caching its slot by shape.
/// Prototypes with accessors are dictionaries and fall back to the dictionary lookup.
#[inline]
pub(super) fn prototype_field_init(vm: &mut Vm, home: ObjectId) -> Option<Value> {
    let header = vm.heap.header(home);
    if header.shape.is_dynamic() {
        let known = vm.constructor_shapes.field_inits[header.shape.0 as usize & (REMEMBERED - 1)];
        if known.shape == header.shape {
            return Some(read_own_slot(vm, home, header, known.slot));
        }
    }
    find_field_init(vm, home, header)
}

#[cold]
fn find_field_init(vm: &mut Vm, home: ObjectId, header: ObjHeader) -> Option<Value> {
    let name = crate::compiler::private_atom(Atom::FIELD_INIT);
    if header.shape.is_dynamic() {
        let slot = vm.heap.shapes.lookup(header.shape, name)?;
        vm.constructor_shapes.field_inits[header.shape.0 as usize & (REMEMBERED - 1)] = Known {
            shape: header.shape,
            slot: slot.offset,
        };
        return Some(read_own_slot(vm, home, header, slot.offset));
    }
    super::property::own_private(vm, home, name).map(|(_, value, _)| value)
}

#[cfg(test)]
#[path = "instance_of_tests.rs"]
mod tests;
