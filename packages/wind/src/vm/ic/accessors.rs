// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cached accessor dispatch: trivial getters, JS and native accessor entries, and the
//! typed-array `length` and stateless native getter fast paths.

use crate::atom::Atom;
use crate::builtins::typed_array::view::{FAST_DATA_VIEW, VIEW_OOB};
use crate::compiler::bytecode::entry::{TrivialTag, is_trivial_const};
use crate::compiler::bytecode::{ChunkBody, IcKind, InlineCache, PicEntry};
use crate::heap::ObjectKind;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::prop_policy::{allows_accessor_receiver, is_global, is_kind_computed_atom};
use crate::vm::{OpResult, Vm};

use super::may_have_accessor;
use super::proto_cache::{self, Accessor, AccessorEntry, FastTarget};

pub(crate) const ACCESSOR_TRIVIAL_BIT: u32 = 1 << 8;
pub(crate) const OWN_ACCESSOR_PAIR_BIT: u32 = 1 << 8;
const ACCESSOR_AUX_MASK: u64 = !((ACCESSOR_TRIVIAL_BIT as u64) << 32);
pub(crate) const FAST_NATIVE_GETTER: u32 = 1;
const FAST_DV_BYTE_LENGTH: u32 = 2;

/// Side-effect-free 1-to-4-word getter patterns evaluated without pushing a call frame.
/// Holds only primitives, atoms, shape ids, or closure-owned upvalue indices (never GC roots).
#[derive(Clone, Copy)]
pub(crate) enum TrivialGetter {
    None,
    Const(Value),
    This,
    Upval(u32),
    OwnField {
        atom: Atom,
        shape: ShapeId,
        offset: u16,
    },
    ProxyForward,
}

pub(super) const TRIVIAL_NONE: u8 = 0;
const TRIVIAL_CONST: u8 = 1;
const TRIVIAL_THIS: u8 = 2;
const TRIVIAL_UPVAL: u8 = 3;
const TRIVIAL_OWN_FIELD: u8 = 4;
const TRIVIAL_PROXY_FORWARD: u8 = 5;

impl AccessorEntry {
    pub(super) const EMPTY: Self = Self {
        subject: 0,
        epoch: 0,
        code_epoch_flags: 0,
        trivial_data: 0,
        target: None,
    };

    #[inline(always)]
    pub(super) fn flags(self) -> u8 {
        (self.code_epoch_flags as u8) & 0x47
    }

    #[inline(always)]
    pub(super) fn code_epoch(self) -> u32 {
        self.code_epoch_flags >> 8
    }

    #[inline(always)]
    pub(super) fn trivial(self) -> TrivialGetter {
        TrivialGetter::unpack(
            ((self.code_epoch_flags as u8) >> proto_cache::TRIVIAL_SHIFT)
                & proto_cache::TRIVIAL_MASK,
            self.trivial_data,
        )
    }

    #[inline(always)]
    pub(super) fn set_trivial(&mut self, tag: u8, data: u64) {
        self.trivial_data = data;
        self.code_epoch_flags = (self.code_epoch_flags & !0x38)
            | u32::from((tag & proto_cache::TRIVIAL_MASK) << proto_cache::TRIVIAL_SHIFT);
    }

    #[inline(always)]
    pub(super) fn target(self) -> Option<FastTarget> {
        self.target
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        subject: u64,
        epoch: u32,
        code_epoch: u32,
        flags: u8,
        tag: u8,
        trivial_data: u64,
        target: FastTarget,
    ) -> Self {
        debug_assert_ne!(epoch, u32::MAX);
        let code_epoch_flags = ((code_epoch & proto_cache::CODE_EPOCH_MASK) << 8)
            | u32::from(flags)
            | u32::from((tag & proto_cache::TRIVIAL_MASK) << proto_cache::TRIVIAL_SHIFT);
        Self {
            subject,
            epoch,
            code_epoch_flags,
            trivial_data,
            target: Some(target),
        }
    }
}

impl TrivialGetter {
    #[inline(always)]
    pub(super) fn pack(self) -> (u8, u64) {
        match self {
            Self::None => (TRIVIAL_NONE, 0),
            Self::Const(val) => (TRIVIAL_CONST, val.to_bits()),
            Self::This => (TRIVIAL_THIS, 0),
            Self::Upval(raw) => (TRIVIAL_UPVAL, u64::from(raw)),
            Self::OwnField {
                atom,
                shape,
                offset,
            } => {
                let shape16 = if shape.0 <= u16::MAX as u32 {
                    shape.0 as u16
                } else {
                    0
                };
                let data =
                    u64::from(atom.0) | (u64::from(shape16) << 32) | (u64::from(offset) << 48);
                (TRIVIAL_OWN_FIELD, data)
            }
            Self::ProxyForward => (TRIVIAL_PROXY_FORWARD, 0),
        }
    }

    #[inline(always)]
    pub(super) fn unpack(tag: u8, data: u64) -> Self {
        match tag {
            TRIVIAL_CONST => Self::Const(Value::from_bits(data)),
            TRIVIAL_THIS => Self::This,
            TRIVIAL_UPVAL => Self::Upval(data as u32),
            TRIVIAL_OWN_FIELD => Self::OwnField {
                atom: Atom(data as u32),
                shape: ShapeId(((data >> 32) & 0xFFFF) as u32),
                offset: (data >> 48) as u16,
            },
            TRIVIAL_PROXY_FORWARD => Self::ProxyForward,
            _ => Self::None,
        }
    }
}

/// Looks up a cached plain `Target` for a getter `Value` read from an ordinary shape slot.
/// Shifts right by 1 because closure cells are 2-granule aligned, avoiding half-empty tables.
#[inline(always)]
pub(crate) fn probe_shape_getter(vm: &Vm, getter: Value) -> Option<crate::vm::call::Target> {
    let entries = vm.proto_cache.getters.as_deref()?;
    let bits = getter.to_bits();
    let entry = &entries[((bits as usize) >> 1) & proto_cache::GETTERS_MASK];
    if entry.subject == bits
        && entry.epoch == vm.heap.shapes.gc_object_epoch()
        && entry.code_epoch() == vm.chunks.evictions()
        && entry.flags() == proto_cache::ACCESSOR_SHAPE
    {
        return proto_cache::js_target(entry.target());
    }
    None
}

/// Checks whether `trap` is a `(t, k) => t[k]` closure, classifying fresh closures once.
/// Lets repeated proxy constructions at a warmed IC site hit `eval_fast_proxy_get`.
#[inline(always)]
fn is_proxy_forward_trap(vm: &mut Vm, trap: Value) -> bool {
    let bits = trap.to_bits();
    let idx = ((bits as usize) >> 1) & proto_cache::GETTERS_MASK;
    if let Some(entries) = vm.proto_cache.getters.as_deref() {
        let entry = &entries[idx];
        if entry.subject == bits
            && entry.epoch == vm.heap.shapes.gc_object_epoch()
            && entry.code_epoch() == vm.chunks.evictions()
            && entry.flags() == proto_cache::ACCESSOR_SHAPE
        {
            return matches!(entry.trivial(), TrivialGetter::ProxyForward);
        }
    }
    classify_proxy_forward_miss(vm, trap)
}

#[cold]
#[inline(never)]
fn classify_proxy_forward_miss(vm: &mut Vm, trap: Value) -> bool {
    let Some(id) = trap.as_object() else {
        return false;
    };
    let Some(target) = crate::vm::call::find_plain(vm, id) else {
        return false;
    };
    matches!(
        record_shape_getter(vm, trap, target),
        TrivialGetter::ProxyForward
    )
}

/// Classifies a non-capturing proxy `get` trap and records it in `ProtoCache::getters`.
/// Returns `true` when the trap body is `(t, k) => t[k]` so the IC can warm for it.
#[cold]
#[inline(never)]
pub(crate) fn record_proxy_forward_trap(
    vm: &mut Vm,
    trap: Value,
    target: crate::vm::call::Target,
) -> bool {
    let bits = trap.to_bits();
    let idx = ((bits as usize) >> 1) & proto_cache::GETTERS_MASK;
    if let Some(entries) = vm.proto_cache.getters.as_deref() {
        let entry = &entries[idx];
        if entry.subject == bits
            && entry.epoch == vm.heap.shapes.gc_object_epoch()
            && entry.code_epoch() == vm.chunks.evictions()
            && entry.flags() == proto_cache::ACCESSOR_SHAPE
        {
            return matches!(entry.trivial(), TrivialGetter::ProxyForward);
        }
    }
    matches!(
        record_shape_getter(vm, trap, target),
        TrivialGetter::ProxyForward
    )
}

/// Records a resolved plain `Target` for a shape-slot getter at the current GC/code epochs.
/// Lazy chunks are skipped because compilation replaces their `ChunkBody` pointer.
#[cold]
#[inline(never)]
pub(crate) fn record_shape_getter(
    vm: &mut Vm,
    getter: Value,
    target: crate::vm::call::Target,
) -> TrivialGetter {
    let Some(chunk) = vm
        .chunks
        .get(target.chunk)
        .and_then(|entry| entry.as_resident())
    else {
        return TrivialGetter::None;
    };
    if chunk.lazy_id().is_some() {
        return TrivialGetter::None;
    }
    let trivial = bind_trivial(vm, target);
    let (tag, data) = trivial.pack();
    if vm.chunks.evictions() > proto_cache::CODE_EPOCH_MASK {
        return trivial;
    }
    let bits = getter.to_bits();
    let idx = ((bits as usize) >> 1) & proto_cache::GETTERS_MASK;
    let gc_epoch = vm.fresh_gc_object_epoch();
    proto_cache::getters_mut(vm)[idx] = AccessorEntry::new(
        bits,
        gc_epoch,
        vm.chunks.evictions(),
        proto_cache::ACCESSOR_SHAPE,
        tag,
        data,
        FastTarget::Js(target),
    );
    trivial
}

/// Matches `(t, k) => t[k]` (`GetElem dst, 1, 2; Return dst, 0`) with no prologue.
/// Default, rest, destructured, async, or generator traps emit different entry words.
fn is_forwarding_get_trap_body(body: &ChunkBody, entry: crate::compiler::bytecode::Entry) -> bool {
    use crate::compiler::bytecode::{Opcode, decode_a, decode_b, decode_bx, decode_c, decode_op};
    if !entry.has(crate::compiler::bytecode::Entry::CALLS)
        || entry.has(crate::compiler::bytecode::Entry::ASYNC_SYNC)
        || entry.has(crate::compiler::bytecode::Entry::CAPTURES)
        || body.code.len() < 2
    {
        return false;
    }
    let first = body.code[0];
    let second = body.code[1];
    let dst = decode_a(first);
    decode_op(first) == Opcode::GetElem
        && dst != 0
        && decode_b(first) == 1
        && decode_c(first) == 2
        && decode_op(second) == Opcode::Return
        && decode_bx(second) == 0
        && decode_a(second) == dst
}

/// Binds the compile-time trivial getter pattern in `target.entry` to the values it returns.
#[cold]
#[inline(never)]
pub(super) fn bind_trivial(vm: &Vm, target: crate::vm::call::Target) -> TrivialGetter {
    let entry = target.entry;
    let Some(body) = vm
        .chunks
        .get(target.chunk)
        .and_then(|chunk| chunk.as_resident())
    else {
        return TrivialGetter::None;
    };
    if body.lazy_id().is_some() {
        return TrivialGetter::None;
    }
    let arg = entry.trivial_arg();
    match TrivialTag::from_raw(entry.trivial_tag()) {
        TrivialTag::None => {
            if is_forwarding_get_trap_body(body, entry) {
                TrivialGetter::ProxyForward
            } else {
                TrivialGetter::None
            }
        }
        TrivialTag::Prim => trivial_prim(arg),
        TrivialTag::Smi => TrivialGetter::Const(Value::from_i32(i32::from(arg as i16))),
        TrivialTag::ConstIdx => match body.consts.get(usize::from(arg)).copied() {
            Some(value) if is_trivial_const(value) => TrivialGetter::Const(value),
            _ => TrivialGetter::None,
        },
        TrivialTag::UpvalIdx => trivial_upval(vm, target.closure, usize::from(arg)),
        TrivialTag::OwnFieldIc => trivial_own_field(vm, body, arg as u8),
    }
}

/// The primitive that a `TrivialTag::Prim` argument names, or `None` past the last one.
fn trivial_prim(arg: u16) -> TrivialGetter {
    match arg {
        0 => TrivialGetter::Const(Value::UNDEFINED),
        1 => TrivialGetter::Const(Value::NULL),
        2 => TrivialGetter::Const(Value::FALSE),
        3 => TrivialGetter::Const(Value::TRUE),
        4 => TrivialGetter::This,
        _ => TrivialGetter::None,
    }
}

fn trivial_upval(vm: &Vm, closure: ObjectId, idx: usize) -> TrivialGetter {
    let Some((index, _, marks)) = crate::vm::call::closure_parts(vm, closure) else {
        return TrivialGetter::None;
    };
    let list_id = if marks & crate::heap::FLAG_INLINE_UPVALS != 0 {
        let Some(id) = crate::heap::UpvalListId::from_raw(index) else {
            return TrivialGetter::None;
        };
        id
    } else {
        let Some(data) = vm.heap.closures.get_raw(index) else {
            return TrivialGetter::None;
        };
        data.upvalues
    };
    let Some(upval) = vm.heap.upval_lists.slice(list_id).get(idx) else {
        return TrivialGetter::None;
    };
    TrivialGetter::Upval(upval.raw())
}

fn trivial_own_field(vm: &Vm, body: &ChunkBody, ic_index: u8) -> TrivialGetter {
    let Some(ic) = body.ics.get(usize::from(ic_index)) else {
        return TrivialGetter::None;
    };
    let atom = ic.atom;
    if atom == vm.atom_prototype || is_kind_computed_atom(vm, atom) {
        return TrivialGetter::None;
    }
    TrivialGetter::OwnField {
        atom,
        shape: ShapeId::EMPTY,
        offset: 0,
    }
}

#[cold]
#[inline(never)]
fn fill_shape_getter(vm: &mut Vm, getter: Value) -> TrivialGetter {
    let bits = getter.to_bits();
    let idx = ((bits as usize) >> 1) & proto_cache::GETTERS_MASK;
    if vm.proto_cache.getters.as_deref().is_some_and(|entries| {
        entries[idx].subject == bits && entries[idx].flags() == proto_cache::ACCESSOR_SHAPE
    }) {
        proto_cache::note_getter_miss(vm);
    }
    let Some(callee) = getter.as_object() else {
        return TrivialGetter::None;
    };
    let Some(target) = crate::vm::call::find_plain(vm, callee) else {
        return TrivialGetter::None;
    };
    record_shape_getter(vm, getter, target)
}

#[inline(always)]
fn read_upval(vm: &Vm, upval_raw: u32) -> Value {
    let Some(&cell) = vm.heap.upvalues.get_raw(upval_raw) else {
        return Value::EMPTY;
    };
    if let Some(value) = cell.closed_value() {
        return value;
    }
    vm.regs
        .get(cell.slot_unchecked())
        .copied()
        .unwrap_or(Value::EMPTY)
}

#[cold]
#[inline(never)]
fn own_field_miss(
    vm: &mut Vm,
    word3: u64,
    id: ObjectId,
    id_shape: ShapeId,
    atom: Atom,
    idx: usize,
) -> Value {
    if !id_shape.is_dynamic() || is_global(vm, id) {
        return Value::EMPTY;
    }
    let Some(prop) = proto_cache::place(vm, id_shape, atom) else {
        return Value::EMPTY;
    };
    if prop.flags.is_accessor() {
        return Value::EMPTY;
    }
    let updated = TrivialGetter::OwnField {
        atom,
        shape: id_shape,
        offset: prop.offset,
    };
    let (tag, data) = updated.pack();
    if let Some(entries) = vm.proto_cache.getters.as_deref_mut() {
        entries[idx].set_trivial(tag, data);
    }
    let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    super::own_value(vm, cells, id, word3, u32::from(prop.offset))
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn eval_trivial(
    vm: &mut Vm,
    cells: *mut u64,
    word0: u64,
    word3: u64,
    recv: Value,
    id: ObjectId,
    trivial: TrivialGetter,
    idx: usize,
) -> Value {
    match trivial {
        TrivialGetter::None | TrivialGetter::ProxyForward => Value::EMPTY,
        TrivialGetter::Const(val) => val,
        TrivialGetter::This => recv,
        TrivialGetter::Upval(upval_raw) => read_upval(vm, upval_raw),
        TrivialGetter::OwnField {
            atom,
            shape,
            offset,
        } => {
            if ((word3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64 {
                return Value::EMPTY;
            }
            let id_shape = ShapeId(word0 as u32);
            if id_shape == shape && id_shape.is_dynamic() {
                return super::own_value(vm, cells, id, word3, u32::from(offset));
            }
            own_field_miss(vm, word3, id, id_shape, atom, idx)
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn eval_own(
    vm: &mut Vm,
    mut cells: *mut u64,
    word0: u64,
    word3: u64,
    recv: Value,
    id: ObjectId,
    slot: u32,
    is_pair: bool,
) -> Value {
    let raw = super::own_value(vm, cells, id, word3, slot);
    if raw.is_empty() {
        return Value::EMPTY;
    }
    let getter = if is_pair {
        let Some(pair) = raw.as_object() else {
            return Value::EMPTY;
        };
        let payload = vm
            .heap
            .cells
            .get(pair.raw() as usize + 1)
            .map_or(0, |cell| cell[0]);
        let get_raw = payload as u32;
        if get_raw == 0 || get_raw == (payload >> 32) as u32 {
            return Value::EMPTY;
        }
        let Some(getter_id) = ObjectId::from_raw(get_raw) else {
            return Value::EMPTY;
        };
        Value::from_object(getter_id)
    } else {
        raw
    };
    let bits = getter.to_bits();
    let idx = ((bits as usize) >> 1) & proto_cache::GETTERS_MASK;
    let cached = {
        let entries = vm.proto_cache.getters.as_deref();
        match entries {
            Some(entries)
                if entries[idx].subject == bits
                    && entries[idx].epoch == vm.heap.shapes.gc_object_epoch()
                    && entries[idx].code_epoch() == vm.chunks.evictions()
                    && entries[idx].flags() == proto_cache::ACCESSOR_SHAPE =>
            {
                Some(entries[idx].trivial())
            }
            _ => None,
        }
    };
    let trivial = match cached {
        Some(trivial) => trivial,
        None => {
            let trivial = fill_shape_getter(vm, getter);
            // `fill_shape_getter` borrows `vm` mutably and may compile a lazy chunk, growing or
            // retagging `vm.heap.cells`, so reload `cells` before `eval_trivial` reads through it.
            cells = vm.heap.cells.as_mut_ptr() as *mut u64;
            trivial
        }
    };
    eval_trivial(vm, cells, word0, word3, recv, id, trivial, idx)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn eval_proto(
    vm: &mut Vm,
    cells: *mut u64,
    word0: u64,
    word3: u64,
    atom: Atom,
    recv: Value,
    id: ObjectId,
    slot: u32,
) -> Value {
    let found = {
        let Some(getters) = vm.proto_cache.getters.as_deref() else {
            return Value::EMPTY;
        };
        let mut found = None;
        if word0 as u32 == ShapeId::DICT.0 {
            if ((word3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64 {
                return Value::EMPTY;
            }
            let set = proto_cache::getter_set(id.raw(), atom);
            let subj = proto_cache::subject(id.raw(), atom);
            let own_epoch = vm.heap.shapes.own_accessor_epoch();
            let code_epoch = vm.chunks.evictions();
            for idx in [set, set + 2] {
                let entry = &getters[idx];
                if entry.subject == subj
                    && entry.epoch == own_epoch
                    && entry.code_epoch() == code_epoch
                    && entry.flags()
                        & (proto_cache::ACCESSOR_OWN
                            | proto_cache::ACCESSOR_SETTER
                            | proto_cache::ACCESSOR_SHAPE)
                        == proto_cache::ACCESSOR_OWN
                {
                    found = Some((idx, entry.trivial()));
                    break;
                }
            }
        } else if let Some(proto) = ObjectId::from_raw((word0 >> 32) as u32)
            && let Some(entry) = getters.get(slot as usize)
        {
            let above = entry.flags() & proto_cache::ACCESSOR_ABOVE != 0;
            if entry.flags()
                & (proto_cache::ACCESSOR_OWN
                    | proto_cache::ACCESSOR_SETTER
                    | proto_cache::ACCESSOR_SHAPE)
                == 0
                && entry.code_epoch() == vm.chunks.evictions()
                && entry.subject == proto_cache::subject(proto.raw(), atom)
                && entry.epoch == proto_cache::epoch(vm, proto, above)
            {
                found = Some((slot as usize, entry.trivial()));
            }
        }
        found
    };
    let Some((idx, trivial)) = found else {
        return Value::EMPTY;
    };
    eval_trivial(vm, cells, word0, word3, recv, id, trivial, idx)
}

#[inline(never)]
pub(super) fn eval_accessor_fast(
    vm: &mut Vm,
    cells: *mut u64,
    ic_index: u8,
    slot_aux: u64,
    recv: Value,
) -> Value {
    let Some(id) = recv.as_object() else {
        return Value::EMPTY;
    };
    let (shape, atom) = {
        let ic = crate::vm::dispatch_cold::active_ic(vm, ic_index);
        (ic.shape, ic.atom)
    };
    let (word0, word3) = (
        super::header_word(cells, id, 0),
        super::header_word(cells, id, 3),
    );
    if word0 as u32 != shape.0 || vm.frames.len() >= vm.heap.call_limit() {
        return Value::EMPTY;
    }
    let kind = ((word3 >> 16) & 0xFF) as u8;
    let aux = slot_aux as u32;
    if (aux & 0xFF) == IcKind::OwnAccessor as u32 {
        if !allows_accessor_receiver(vm, kind, atom) {
            return Value::EMPTY;
        }
        eval_own(
            vm,
            cells,
            word0,
            word3,
            recv,
            id,
            (slot_aux >> 32) as u32,
            aux & OWN_ACCESSOR_PAIR_BIT != 0,
        )
    } else if allows_accessor_receiver(vm, kind, atom) {
        eval_proto(
            vm,
            cells,
            word0,
            word3,
            atom,
            recv,
            id,
            (slot_aux >> 32) as u32,
        )
    } else {
        Value::EMPTY
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn eval_own_pic(
    vm: &mut Vm,
    cells: *mut u64,
    word0: u64,
    word3: u64,
    atom: Atom,
    recv: Value,
    id: ObjectId,
    slot: u32,
    is_pair: bool,
) -> Value {
    if !allows_accessor_receiver(vm, ((word3 >> 16) & 0xFF) as u8, atom)
        || vm.frames.len() >= vm.heap.call_limit()
    {
        return Value::EMPTY;
    }
    eval_own(vm, cells, word0, word3, recv, id, slot, is_pair)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn eval_proto_pic(
    vm: &mut Vm,
    cells: *mut u64,
    word0: u64,
    word3: u64,
    atom: Atom,
    recv: Value,
    id: ObjectId,
    slot: u32,
) -> Value {
    if !allows_accessor_receiver(vm, ((word3 >> 16) & 0xFF) as u8, atom)
        || vm.frames.len() >= vm.heap.call_limit()
    {
        return Value::EMPTY;
    }
    eval_proto(vm, cells, word0, word3, atom, recv, id, slot)
}

/// Polymorphic getter match returned to `enter_prop_get_fast` from a single PIC scan.
/// Separates own shape-slot offsets from `ProtoCache::getters` indices.
#[derive(Clone, Copy)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum PicGetAccessor {
    OwnSlot(u32),
    OwnPairSlot(u32),
    ProtoSlot(u32),
}

#[inline(always)]
fn own_pic_accessor(shape_aux: u64, slot: u32) -> PicGetAccessor {
    if ((shape_aux >> 32) as u32) & OWN_ACCESSOR_PAIR_BIT != 0 {
        PicGetAccessor::OwnPairSlot(slot)
    } else {
        PicGetAccessor::OwnSlot(slot)
    }
}

/// Finds an `IcKind::OwnAccessor` or `IcKind::Accessor` PIC entry in one pass.
/// Unrolls the first two slots where polymorphic getter sites almost always hit.
#[inline(always)]
pub(crate) fn pic_get_accessor(vm: &Vm, pic_index: u32, shape: ShapeId) -> Option<PicGetAccessor> {
    let table = crate::vm::dispatch_cold::active_chunk_body(vm)
        .pics
        .get(pic_index as usize)?;
    let want_own = u64::from(shape.0) | (u64::from(IcKind::OwnAccessor as u32) << 32);
    let want_acc = u64::from(shape.0) | (u64::from(IcKind::Accessor as u32) << 32);
    let s0 = table.shape_aux[0];
    if (s0 & ACCESSOR_AUX_MASK) == want_own {
        return Some(own_pic_accessor(s0, table.slot_or_target[0]));
    }
    if (s0 & ACCESSOR_AUX_MASK) == want_acc {
        return Some(PicGetAccessor::ProtoSlot(table.slot_or_target[0]));
    }
    let s1 = table.shape_aux[1];
    if (s1 & ACCESSOR_AUX_MASK) == want_own {
        return Some(own_pic_accessor(s1, table.slot_or_target[1]));
    }
    if (s1 & ACCESSOR_AUX_MASK) == want_acc {
        return Some(PicGetAccessor::ProtoSlot(table.slot_or_target[1]));
    }
    if s1 == PicEntry::EMPTY_SHAPE_AUX {
        return None;
    }
    for index in 2..table.shape_aux.len() {
        let sa = table.shape_aux[index];
        if (sa & ACCESSOR_AUX_MASK) == want_own {
            return Some(own_pic_accessor(sa, table.slot_or_target[index]));
        }
        if (sa & ACCESSOR_AUX_MASK) == want_acc {
            return Some(PicGetAccessor::ProtoSlot(table.slot_or_target[index]));
        }
        if sa == PicEntry::EMPTY_SHAPE_AUX {
            break;
        }
    }
    None
}

/// Polymorphic setter match returned to `enter_prop_set_fast` from a single PIC scan.
/// Separates own pair slots from `ProtoCache::getters` indices.
#[derive(Clone, Copy)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum PicSetAccessor {
    OwnPairSlot(u32),
    ProtoSlot(u32),
}

/// Finds an `IcKind::OwnAccessor` pair or `IcKind::Accessor` PIC entry in one pass.
/// Own pair entries need the packed setter slot; proto entries use the getters index.
#[inline(always)]
pub(crate) fn pic_set_accessor(vm: &Vm, pic_index: u32, shape: ShapeId) -> Option<PicSetAccessor> {
    let table = crate::vm::dispatch_cold::active_chunk_body(vm)
        .pics
        .get(pic_index as usize)?;
    let want_own_pair =
        u64::from(shape.0) | (u64::from(IcKind::OwnAccessor as u32 | OWN_ACCESSOR_PAIR_BIT) << 32);
    let want_acc = u64::from(shape.0) | (u64::from(IcKind::Accessor as u32) << 32);
    let s0 = table.shape_aux[0];
    if s0 == want_own_pair {
        return Some(PicSetAccessor::OwnPairSlot(table.slot_or_target[0]));
    }
    if (s0 & ACCESSOR_AUX_MASK) == want_acc {
        return Some(PicSetAccessor::ProtoSlot(table.slot_or_target[0]));
    }
    let s1 = table.shape_aux[1];
    if s1 == want_own_pair {
        return Some(PicSetAccessor::OwnPairSlot(table.slot_or_target[1]));
    }
    if (s1 & ACCESSOR_AUX_MASK) == want_acc {
        return Some(PicSetAccessor::ProtoSlot(table.slot_or_target[1]));
    }
    if s1 == PicEntry::EMPTY_SHAPE_AUX {
        return None;
    }
    for index in 2..table.shape_aux.len() {
        let sa = table.shape_aux[index];
        if sa == want_own_pair {
            return Some(PicSetAccessor::OwnPairSlot(table.slot_or_target[index]));
        }
        if (sa & ACCESSOR_AUX_MASK) == want_acc {
            return Some(PicSetAccessor::ProtoSlot(table.slot_or_target[index]));
        }
        if sa == PicEntry::EMPTY_SHAPE_AUX {
            break;
        }
    }
    None
}

/// What happened when the miss path tried to run a cached accessor in the current loop.
#[derive(Clone, Copy)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum Entered {
    Entered,
    Done(OpResult),
    Absent,
    Failed(Value),
}

/// Finds an `IcKind::Accessor` PIC slot in one pass using a single 64-bit shape+kind key.
/// Unrolls the first three slots where polymorphic accessor sites almost always hit.
#[inline(always)]
pub(crate) fn pic_accessor_slot(vm: &Vm, pic_index: u32, shape: ShapeId) -> Option<u32> {
    let table = crate::vm::dispatch_cold::active_chunk_body(vm)
        .pics
        .get(pic_index as usize)?;
    let want = u64::from(shape.0) | (u64::from(IcKind::Accessor as u32) << 32);
    if (table.shape_aux[0] & ACCESSOR_AUX_MASK) == want {
        return Some(table.slot_or_target[0]);
    }
    if (table.shape_aux[1] & ACCESSOR_AUX_MASK) == want {
        return Some(table.slot_or_target[1]);
    }
    let s2 = table.shape_aux[2];
    if (s2 & ACCESSOR_AUX_MASK) == want {
        return Some(table.slot_or_target[2]);
    }
    if s2 == PicEntry::EMPTY_SHAPE_AUX {
        return None;
    }
    for index in 3..table.shape_aux.len() {
        let sa = table.shape_aux[index];
        if (sa & ACCESSOR_AUX_MASK) == want {
            return Some(table.slot_or_target[index]);
        }
        if sa == PicEntry::EMPTY_SHAPE_AUX {
            break;
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn store_accessor_slot(
    vm: &mut Vm,
    chunk: ChunkId,
    ic_index: usize,
    _cache: InlineCache,
    shape: ShapeId,
    slot: u32,
    is_trivial: bool,
    is_setter: bool,
) {
    let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_verified_mut())
    else {
        return;
    };
    let aux = IcKind::Accessor as u32 | if is_trivial { ACCESSOR_TRIVIAL_BIT } else { 0 };
    body.store_accessor_slot(ic_index, shape, slot, aux, is_setter);
}

/// Whether a polymorphic site holds an accessor entry for `shape`.
#[inline(never)]
fn pic_promises_accessor(vm: &Vm, cache: InlineCache, shape: ShapeId) -> bool {
    let Some(chunk) = vm.frames.last().map(|frame| frame.chunk()) else {
        return false;
    };
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return false;
    };
    let Some(table) = body.pics.get(cache.slot_or_pic() as usize) else {
        return false;
    };
    let len = table.len();
    table.shape_aux[..len].iter().any(|&shape_aux| {
        let aux = (shape_aux >> 32) as u32;
        ShapeId(shape_aux as u32) == shape && aux & 0xFF == IcKind::Accessor as u32
    })
}

/// Returns the accessor that `cache` promises for objects like this one. The chunk of the
/// running frame has to own the cache, because that is where its table is.
fn cached_accessor(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Accessor> {
    debug_assert!(may_have_accessor(cache.aux()));
    let kind = cache.aux() & 0xFF;
    let id = object.as_object()?;
    let shape = vm.heap.shape_of(id);
    let expected = if kind == IcKind::Accessor as u32 {
        cache.shape == shape
    } else if kind == IcKind::Megamorphic as u32 {
        cache.aux_meta() != 0
    } else {
        pic_promises_accessor(vm, cache, shape)
    };
    if !expected {
        return None;
    }
    // `caller` and `arguments` of all functions share one function that throws, as getter and as
    // setter. The general path knows the functions for which it has to answer instead.
    proto_cache::accessor(vm, id, cache.atom, kind == IcKind::Megamorphic as u32)
        .filter(|found| found.getter.to_bits() != found.setter.to_bits())
}

pub(crate) fn cached_getter(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Value> {
    cached_accessor(vm, cache, object).map(|accessor| accessor.getter)
}

/// An assignment to the global object can also change a binding outside of it. The general path
/// takes care of that, so it keeps all assignments to that object.
pub(crate) fn cached_setter(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Value> {
    if is_global(vm, object.as_object()?) {
        return None;
    }
    cached_accessor(vm, cache, object).map(|accessor| accessor.setter)
}

/// Every typed array has its length in its view when its lookup reaches the original getter.
/// Callers have checked its shape, which would show a property of that name.
#[inline(never)]
fn typed_length_slow(vm: &Vm, id: ObjectId, proto: Option<ObjectId>) -> Value {
    let Some(view) = crate::vm::property::typed_view(vm, id) else {
        return Value::EMPTY;
    };
    if view.kind == crate::realm::TYPED_DATA_VIEW || !proto_cache::typed_length_valid(vm, proto) {
        return Value::EMPTY;
    }
    let header = vm.heap.header(id);
    let oob = header.flags & VIEW_OOB != 0;
    let detached = view.buffer.is_some_and(|buffer| {
        vm.heap.kind_of(buffer) == ObjectKind::ArrayBuffer
            && vm
                .heap
                .array_buffers
                .get_raw(vm.heap.header(buffer).payload as u32)
                .is_some_and(|data| data.is_detached())
    });
    if oob || detached {
        Value::ZERO
    } else {
        Value::from_u32(view.length)
    }
}

/// Whether `id` inherits `length` from the original getter on `%TypedArray%.prototype`.
/// Any own property before that object, or a replacement getter, keeps the fast path away.
pub(in super::super) fn typed_length_fill(vm: &mut Vm, id: ObjectId) -> bool {
    let Some(ta_proto) = vm.intrinsics.typed_array_proto else {
        return false;
    };
    let Some(original) = vm.intrinsics.typed_array_length_getter else {
        return false;
    };
    let Some(start) = vm.heap.header(id).proto else {
        return false;
    };
    let mut current = start;
    loop {
        let header = vm.heap.header(current);
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy)
            || header.shape == ShapeId::PROXY
        {
            return false;
        }
        let own = crate::vm::property::own_private(vm, current, Atom::LENGTH);
        if current == ta_proto {
            let valid = own.is_some_and(|(flags, getter, _)| {
                flags.is_accessor() && getter.as_object() == Some(original)
            });
            if valid {
                proto_cache::remember_typed_length(vm, start, ta_proto);
            }
            return valid;
        }
        if own.is_some() {
            return false;
        }
        let Some(next) = header.proto else {
            return false;
        };
        current = next;
    }
}

/// Classifies a cached stateless getter for `IcKind::TypedLength` metadata (`1` = generic,
/// `2` = direct `DataView.prototype.byteLength` on `DataView.prototype`).
pub(crate) fn fast_native_getter_tag(vm: &mut Vm, proto: ObjectId, atom: Atom) -> Option<u32> {
    let (callee, above) = proto_cache::probe_getter_entry(vm, proto, atom)?;
    let callee = callee.as_object()?;
    let magic = crate::vm::call::native_getter_magic(vm, callee)?;
    let tag = if magic == proto_cache::NATIVE_DV_BYTE_LENGTH
        && !above
        && Some(proto) == vm.intrinsics.data_view_proto
        && vm.atoms.resolve(atom) == Some("byteLength")
    {
        proto_cache::remember_dv_byte_length(vm, proto);
        FAST_DV_BYTE_LENGTH
    } else {
        FAST_NATIVE_GETTER
    };
    proto_cache::record_native_accessor(vm, proto, atom, callee, magic, above);
    Some(tag)
}

#[inline(always)]
fn fast_native_getter(vm: &Vm, id: ObjectId, proto: Option<ObjectId>, atom: Atom) -> Value {
    let Some(proto) = proto else {
        return Value::EMPTY;
    };
    let Some(native) = proto_cache::probe_native_accessor(vm, proto, atom) else {
        return Value::EMPTY;
    };
    super::super::call::run_fast_getter(vm, native.magic, id)
}

#[inline(always)]
fn read_packed_view_len(
    vm: &Vm,
    cells: *mut u64,
    meta: u32,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> Value {
    let word3 = super::header_word(cells, id, 3);
    if ((word3 >> 16) & 0xFF) != ObjectKind::TypedArray as u64 {
        return Value::EMPTY;
    }
    let fast = (super::header_word(cells, id, 2) >> 32) as u32;
    if fast == 0 {
        return Value::EMPTY;
    }
    let is_dv = (fast & 0xF) == FAST_DATA_VIEW;
    let ok = if meta == 0 {
        !is_dv && proto_cache::typed_length_valid(vm, proto)
    } else {
        is_dv && proto_cache::dv_byte_length_valid(vm, proto)
    };
    if ok {
        Value::from_u32((word3 >> 32) as u32)
    } else {
        Value::EMPTY
    }
}

#[cold]
#[inline(never)]
fn read_typed_length_slow(
    vm: &Vm,
    aux: u32,
    atom: Atom,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> Value {
    if aux >> 8 != 0 {
        return fast_native_getter(vm, id, proto, atom);
    }
    let header = vm.heap.header(id);
    if let Some(length) = super::super::upvalue::unasked_length(vm, header) {
        return length;
    }
    typed_length_slow(vm, id, proto)
}

/// Evaluates trap-less or `(t, k) => t[k]` proxy reads on plain targets without a frame.
/// Returning an own target data property satisfies all proxy `[[Get]]` invariants.
#[inline(never)]
pub(super) fn eval_fast_proxy_get(vm: &mut Vm, atom: Atom, id: ObjectId) -> Value {
    if crate::vm::call_cold::is_private_atom(atom) || vm.frames.len() >= vm.heap.call_limit() {
        return Value::EMPTY;
    }
    let Some(&[_, g1]) = vm
        .heap
        .cells
        .get(id.raw() as usize..)
        .and_then(|s| s.first_chunk::<2>())
    else {
        return Value::EMPTY;
    };
    if ((g1[1] >> 16) & 0xFF) != ObjectKind::Proxy as u64 {
        return Value::EMPTY;
    }
    let payload = g1[0] as u32;
    let Some(&data) = vm.heap.proxies.get_raw(payload) else {
        return Value::EMPTY;
    };
    if data.revoked {
        return Value::EMPTY;
    }
    let Some(trap_opt) = crate::vm::plain_object::read_get_trap(vm, payload, data) else {
        return Value::EMPTY;
    };
    if let Some(trap) = trap_opt
        && !is_proxy_forward_trap(vm, trap)
    {
        return Value::EMPTY;
    }
    let Some(target_id) = data.target.as_object() else {
        return Value::EMPTY;
    };
    if vm.global_object == Some(target_id) {
        return Value::EMPTY;
    }
    let Some(&[tg0, tg1]) = vm
        .heap
        .cells
        .get(target_id.raw() as usize..)
        .and_then(|s| s.first_chunk::<2>())
    else {
        return Value::EMPTY;
    };
    if ((tg1[1] >> 16) & 0xFF) != ObjectKind::Ordinary as u64 || (tg0[1] as u32) != 0 {
        return Value::EMPTY;
    }
    let tshape = ShapeId(tg0[0] as u32);
    if !tshape.is_dynamic() {
        return Value::EMPTY;
    }
    let Some(slot) = proto_cache::place_inline(vm, tshape, atom) else {
        return Value::EMPTY;
    };
    if slot.flags.is_accessor() {
        return Value::EMPTY;
    }
    let inline_cap = ((tg1[1] >> 24) & 0xFF) as u16;
    if slot.offset < inline_cap {
        let off = usize::from(slot.offset);
        vm.heap
            .cells
            .get(target_id.raw() as usize + 2 + (off >> 1))
            .map_or(Value::EMPTY, |cell| Value::from_bits(cell[off & 1]))
    } else {
        vm.heap
            .outside_value(target_id, u32::from(slot.offset) - u32::from(inline_cap))
            .unwrap_or(Value::EMPTY)
    }
}

#[inline(never)]
pub(super) fn pic_typed_length(
    vm: &Vm,
    cells: *mut u64,
    aux: u32,
    atom: Atom,
    id: ObjectId,
) -> Value {
    let proto = ObjectId::from_raw((super::header_word(cells, id, 0) >> 32) as u32);
    let meta = aux >> 8;
    if meta != FAST_NATIVE_GETTER {
        let value = read_packed_view_len(vm, cells, meta, id, proto);
        if !value.is_empty() {
            return value;
        }
    }
    read_typed_length_slow(vm, aux, atom, id, proto)
}

#[inline(never)]
pub(super) fn view_elsewhere(
    vm: &mut Vm,
    cells: *mut u64,
    ic_index: u8,
    aux: u32,
    id: ObjectId,
) -> Value {
    let (shape, atom) = {
        let ic = crate::vm::dispatch_cold::active_ic(vm, ic_index);
        (ic.shape, ic.atom)
    };
    let kind = aux & 0xFF;
    if kind == IcKind::TypedLength as u32 {
        let word0 = super::header_word(cells, id, 0);
        if word0 as u32 != shape.0 {
            return Value::EMPTY;
        }
        if shape == ShapeId::PROXY {
            return eval_fast_proxy_get(vm, atom, id);
        }
        let proto = ObjectId::from_raw((word0 >> 32) as u32);
        let meta = aux >> 8;
        if meta != FAST_NATIVE_GETTER {
            let value = read_packed_view_len(vm, cells, meta, id, proto);
            if !value.is_empty() {
                return value;
            }
        }
        return read_typed_length_slow(vm, aux, atom, id, proto);
    }
    if kind == IcKind::Megamorphic as u32 && aux >> 8 != 0 {
        let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
        proto_cache::find_by_name(vm, cells, id, atom)
    } else {
        Value::EMPTY
    }
}
