// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkBody, ExtOp, IcKind, InlineCache, Opcode, PicEntry, RETURN_UNDEFINED, decode_a, decode_b,
    decode_bx, decode_c, decode_op,
};
use crate::heap::ObjectKind;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::{OpResult, Vm};

use super::may_have_accessor;
use super::proto_cache::{self, Accessor, GetterEntry};

pub(crate) const ACCESSOR_TRIVIAL_BIT: u32 = 1 << 8;
pub(crate) const OWN_ACCESSOR_PAIR_BIT: u32 = 1 << 8;
const ACCESSOR_AUX_MASK: u64 = !((ACCESSOR_TRIVIAL_BIT as u64) << 32);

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
}

pub(super) const TRIVIAL_NONE: u8 = 0;
const TRIVIAL_CONST: u8 = 1;
const TRIVIAL_THIS: u8 = 2;
const TRIVIAL_UPVAL: u8 = 3;
const TRIVIAL_OWN_FIELD: u8 = 4;

impl GetterEntry {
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
    pub(super) fn target(self) -> Option<crate::vm::call::Target> {
        self.target
    }

    #[inline(always)]
    pub(super) fn new(
        subject: u64,
        epoch: u32,
        code_epoch: u32,
        flags: u8,
        tag: u8,
        trivial_data: u64,
        target: crate::vm::call::Target,
    ) -> Self {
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
        && entry.code_epoch() == (vm.chunks.evictions() & proto_cache::CODE_EPOCH_MASK)
        && entry.flags() == proto_cache::ACCESSOR_SHAPE
    {
        return entry.target();
    }
    None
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
    let trivial = classify_trivial(vm, target);
    let (tag, data) = trivial.pack();
    let bits = getter.to_bits();
    let idx = ((bits as usize) >> 1) & proto_cache::GETTERS_MASK;
    proto_cache::getters_mut(vm)[idx] = GetterEntry::new(
        bits,
        vm.heap.shapes.gc_object_epoch(),
        vm.chunks.evictions(),
        proto_cache::ACCESSOR_SHAPE,
        tag,
        data,
        target,
    );
    trivial
}

#[cold]
#[inline(never)]
pub(super) fn classify_trivial(vm: &Vm, target: crate::vm::call::Target) -> TrivialGetter {
    if target.entry.parameters() != 0 {
        return TrivialGetter::None;
    }
    let Some(body) = vm
        .chunks
        .get(target.chunk)
        .and_then(|entry| entry.as_resident())
    else {
        return TrivialGetter::None;
    };
    if body.lazy_id().is_some() || body.code.is_empty() {
        return TrivialGetter::None;
    }
    let code = &body.code[..];
    if decode_op(code[0]) == Opcode::Return
        && decode_a(code[0]) == 0
        && decode_bx(code[0]) == RETURN_UNDEFINED
    {
        return TrivialGetter::Const(Value::UNDEFINED);
    }
    if decode_op(code[0]) == Opcode::Return && decode_a(code[0]) == 0 && decode_bx(code[0]) == 0 {
        return TrivialGetter::This;
    }
    if let [first, ret, ..] = code
        && decode_op(*ret) == Opcode::Return
        && decode_bx(*ret) == 0
        && decode_a(*first) == decode_a(*ret)
    {
        match decode_op(*first) {
            Opcode::LoadSmi => {
                return TrivialGetter::Const(Value::from_i32(i32::from(decode_bx(*first) as i16)));
            }
            Opcode::LoadPrim => {
                return match decode_bx(*first) {
                    0 => TrivialGetter::Const(Value::UNDEFINED),
                    1 => TrivialGetter::Const(Value::NULL),
                    2 => TrivialGetter::Const(Value::FALSE),
                    3 => TrivialGetter::Const(Value::TRUE),
                    5 => TrivialGetter::This,
                    _ => TrivialGetter::None,
                };
            }
            Opcode::LoadConst => {
                let Some(val) = body.consts.get(usize::from(decode_bx(*first))).copied() else {
                    return TrivialGetter::None;
                };
                if !val.is_empty()
                    && (val.is_f64() || val.is_i32() || val.is_bool() || val.is_nullish())
                {
                    return TrivialGetter::Const(val);
                }
                return TrivialGetter::None;
            }
            Opcode::GetUpval => {
                return trivial_upval(vm, target.closure, usize::from(decode_bx(*first)));
            }
            Opcode::GetPropIc if decode_b(*first) == 0 => {
                return trivial_own_field(vm, body, decode_c(*first));
            }
            _ => {}
        }
    }
    if let [first, load_prop, ret, ..] = code
        && decode_op(*first) == Opcode::LoadPrim
        && decode_bx(*first) == 5
        && decode_op(*load_prop) == Opcode::GetPropIc
        && decode_b(*load_prop) == decode_a(*first)
        && decode_op(*ret) == Opcode::Return
        && decode_bx(*ret) == 0
        && decode_a(*load_prop) == decode_a(*ret)
    {
        return trivial_own_field(vm, body, decode_c(*load_prop));
    }
    if let [first, check, _payload, ret, ..] = code
        && decode_op(*first) == Opcode::GetUpval
        && decode_op(*check) == Opcode::Ext
        && decode_a(*check) == ExtOp::CheckTdz as u8
        && (decode_bx(*check) as u8) == decode_a(*first)
        && decode_op(*ret) == Opcode::Return
        && decode_bx(*ret) == 0
        && decode_a(*ret) == decode_a(*first)
    {
        return trivial_upval(vm, target.closure, usize::from(decode_bx(*first)));
    }
    TrivialGetter::None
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
    let Some(&upval) = vm.heap.upval_lists.slice(list_id).get(idx) else {
        return TrivialGetter::None;
    };
    TrivialGetter::Upval(upval.raw())
}

fn trivial_own_field(vm: &Vm, body: &ChunkBody, ic_index: u8) -> TrivialGetter {
    let Some(ic) = body.ics.get(usize::from(ic_index)) else {
        return TrivialGetter::None;
    };
    let atom = ic.atom;
    if atom == vm.atom_prototype
        || crate::vm::call_cold::is_private_atom(atom)
        || proto_cache::answered_by_kind(vm, atom)
    {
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
    if !id_shape.is_dynamic() || vm.global_object == Some(id) {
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
fn eval_trivial(
    vm: &mut Vm,
    cells: *mut u64,
    word0: u64,
    word3: u64,
    id: ObjectId,
    trivial: TrivialGetter,
    idx: usize,
) -> Value {
    match trivial {
        TrivialGetter::None => Value::EMPTY,
        TrivialGetter::Const(val) => val,
        TrivialGetter::This => Value::from_object(id),
        TrivialGetter::Upval(upval_raw) => read_upval(vm, upval_raw),
        TrivialGetter::OwnField {
            atom,
            shape,
            offset,
        } => {
            let kind = (word3 >> 16) & 0xFF;
            if kind != ObjectKind::Ordinary as u64 && kind != ObjectKind::DomNode as u64 {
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
fn eval_own(
    vm: &mut Vm,
    cells: *mut u64,
    word0: u64,
    word3: u64,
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
                    && entries[idx].code_epoch()
                        == (vm.chunks.evictions() & proto_cache::CODE_EPOCH_MASK)
                    && entries[idx].flags() == proto_cache::ACCESSOR_SHAPE =>
            {
                Some(entries[idx].trivial())
            }
            _ => None,
        }
    };
    let trivial = match cached {
        Some(trivial) => trivial,
        None => fill_shape_getter(vm, getter),
    };
    eval_trivial(vm, cells, word0, word3, id, trivial, idx)
}

#[inline(always)]
fn eval_proto(
    vm: &mut Vm,
    cells: *mut u64,
    word0: u64,
    word3: u64,
    atom: Atom,
    id: ObjectId,
    slot: u32,
) -> Value {
    let found = {
        let Some(getters) = vm.proto_cache.getters.as_deref() else {
            return Value::EMPTY;
        };
        let mut found = None;
        if word0 as u32 == ShapeId::DICT.0 {
            let kind = (word3 >> 16) & 0xFF;
            if kind != ObjectKind::Ordinary as u64 && kind != ObjectKind::DomNode as u64 {
                return Value::EMPTY;
            }
            let set = proto_cache::getter_set(id.raw(), atom);
            let subj = proto_cache::subject(id.raw(), atom);
            let own_epoch = vm.heap.shapes.own_accessor_epoch();
            let code_epoch = vm.chunks.evictions() & proto_cache::CODE_EPOCH_MASK;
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
                && entry.code_epoch() == (vm.chunks.evictions() & proto_cache::CODE_EPOCH_MASK)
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
    eval_trivial(vm, cells, word0, word3, id, trivial, idx)
}

/// Allows ordinary receivers and closures for non-lazy-metadata atoms on trivial proto getters.
/// Closures create `length`, `name`, and `prototype` on first use, so those stay on slow paths.
#[inline(always)]
fn proto_kind_ok(vm: &Vm, kind: u64, atom: Atom) -> bool {
    kind == ObjectKind::Ordinary as u64
        || kind == ObjectKind::DomNode as u64
        || (kind == ObjectKind::Closure as u64
            && atom != Atom::LENGTH
            && atom != Atom::NAME
            && atom != vm.atom_prototype)
}

#[inline(never)]
pub(super) fn eval_accessor_fast(
    vm: &mut Vm,
    cells: *mut u64,
    cache: &InlineCache,
    slot_aux: u64,
    id: ObjectId,
) -> Value {
    let (word0, word3) = (
        super::header_word(cells, id, 0),
        super::header_word(cells, id, 3),
    );
    if word0 as u32 != cache.shape.0 || vm.frames.len() >= vm.heap.call_limit() {
        return Value::EMPTY;
    }
    let kind = (word3 >> 16) & 0xFF;
    let aux = slot_aux as u32;
    if (aux & 0xFF) == IcKind::OwnAccessor as u32 {
        if !proto_kind_ok(vm, kind, cache.atom) {
            return Value::EMPTY;
        }
        eval_own(
            vm,
            cells,
            word0,
            word3,
            id,
            (slot_aux >> 32) as u32,
            aux & OWN_ACCESSOR_PAIR_BIT != 0,
        )
    } else if proto_kind_ok(vm, kind, cache.atom) {
        eval_proto(
            vm,
            cells,
            word0,
            word3,
            cache.atom,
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
    id: ObjectId,
    slot: u32,
    is_pair: bool,
) -> Value {
    if !proto_kind_ok(vm, (word3 >> 16) & 0xFF, atom) || vm.frames.len() >= vm.heap.call_limit() {
        return Value::EMPTY;
    }
    eval_own(vm, cells, word0, word3, id, slot, is_pair)
}

#[inline(always)]
pub(super) fn eval_proto_pic(
    vm: &mut Vm,
    cells: *mut u64,
    word0: u64,
    word3: u64,
    atom: Atom,
    id: ObjectId,
    slot: u32,
) -> Value {
    if !proto_kind_ok(vm, (word3 >> 16) & 0xFF, atom) || vm.frames.len() >= vm.heap.call_limit() {
        return Value::EMPTY;
    }
    eval_proto(vm, cells, word0, word3, atom, id, slot)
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
pub(crate) fn pic_get_accessor(pic_index: u32, shape: ShapeId) -> Option<PicGetAccessor> {
    let table = crate::vm::dispatch_cold::active_chunk_body()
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
pub(crate) fn pic_set_accessor(pic_index: u32, shape: ShapeId) -> Option<PicSetAccessor> {
    let table = crate::vm::dispatch_cold::active_chunk_body()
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
pub(crate) fn pic_accessor_slot(pic_index: u32, shape: ShapeId) -> Option<u32> {
    let table = crate::vm::dispatch_cold::active_chunk_body()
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
    cache: InlineCache,
    shape: ShapeId,
    slot: u32,
    is_trivial: bool,
    is_setter: bool,
) {
    let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_resident_mut())
    else {
        return;
    };
    let aux = IcKind::Accessor as u32 | if is_trivial { ACCESSOR_TRIVIAL_BIT } else { 0 };
    if cache.aux() & 0xFF == IcKind::Accessor as u32 {
        if let Some(ic) = body.ics.get_mut(ic_index) {
            ic.set_slot_or_pic(slot);
            if !is_setter {
                ic.set_aux(aux);
            }
        }
        return;
    }
    if cache.aux() != IcKind::Polymorphic as u32 {
        return;
    }
    let Some(table) = body.pics.get_mut(cache.slot_or_pic() as usize) else {
        return;
    };
    let len = table.len();
    let found = table.shape_aux[..len].iter().position(|&shape_aux| {
        let aux = (shape_aux >> 32) as u32;
        ShapeId(shape_aux as u32) == shape && aux & 0xFF == IcKind::Accessor as u32
    });
    if let Some(index) = found {
        table.slot_or_target[index] = slot;
        if !is_setter {
            let shape_bits = u64::from(table.shape_aux[index] as u32);
            table.shape_aux[index] = shape_bits | (u64::from(aux) << 32);
        }
    }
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
    if object.as_object() == vm.global_object {
        return None;
    }
    cached_accessor(vm, cache, object).map(|accessor| accessor.setter)
}
