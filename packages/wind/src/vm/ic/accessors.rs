//! Cached accessor dispatch: trivial getters, JS and native accessor entries, and the
//! typed-array `length` and stateless native getter fast paths.

use crate::builtins::typed_array::view::{FAST_DATA_VIEW, VIEW_OOB};
use crate::compiler::bytecode::entry::{TrivialTag, is_trivial_const};
use crate::compiler::bytecode::{ChunkBody, IcKind, InlineCache, PicEntry};
use crate::vm::prop_policy::{allows_accessor_receiver, is_global, is_kind_computed_atom};
use super::proto_cache::{self, Accessor, AccessorEntry, FastTarget};
const FAST_NATIVE_GETTER: u32 = 1;
const FAST_DV_BYTE_LENGTH: u32 = 2;
impl AccessorEntry {
    pub(super) fn target(self) -> Option<FastTarget> {
    #[allow(clippy::too_many_arguments)]
        target: FastTarget,
        && entry.code_epoch() == vm.chunks.evictions()
        return proto_cache::js_target(entry.target());
    let trivial = bind_trivial(vm, target);
    if vm.chunks.evictions() > proto_cache::CODE_EPOCH_MASK {
        return trivial;
    }
    proto_cache::getters_mut(vm)[idx] = AccessorEntry::new(
        FastTarget::Js(target),
/// Binds the compile-time trivial getter pattern in `target.entry` to the values it returns.
pub(super) fn bind_trivial(vm: &Vm, target: crate::vm::call::Target) -> TrivialGetter {
    let entry = target.entry;
        .and_then(|chunk| chunk.as_resident())
    if body.lazy_id().is_some() {
    let arg = entry.trivial_arg();
    match TrivialTag::from_raw(entry.trivial_tag()) {
        TrivialTag::None => TrivialGetter::None,
        TrivialTag::Prim => trivial_prim(arg),
        TrivialTag::Smi => TrivialGetter::Const(Value::from_i32(i32::from(arg as i16))),
        TrivialTag::ConstIdx => match body.consts.get(usize::from(arg)).copied() {
            Some(value) if is_trivial_const(value) => TrivialGetter::Const(value),
            _ => TrivialGetter::None,
        },
        TrivialTag::UpvalIdx => trivial_upval(vm, target.closure, usize::from(arg)),
        TrivialTag::OwnFieldIc => trivial_own_field(vm, body, arg as u8),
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
    if atom == vm.atom_prototype || is_kind_computed_atom(vm, atom) {
    if !id_shape.is_dynamic() || is_global(vm, id) {
#[allow(clippy::too_many_arguments)]
    recv: Value,
        TrivialGetter::This => recv,
#[allow(clippy::too_many_arguments)]
    recv: Value,
                    && entries[idx].code_epoch() == vm.chunks.evictions()
    eval_trivial(vm, cells, word0, word3, recv, id, trivial, idx)
#[allow(clippy::too_many_arguments)]
    recv: Value,
            let code_epoch = vm.chunks.evictions();
                && entry.code_epoch() == vm.chunks.evictions()
    eval_trivial(vm, cells, word0, word3, recv, id, trivial, idx)
    recv: Value,
    let kind = ((word3 >> 16) & 0xFF) as u8;
            recv,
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
    recv: Value,
    if !allows_accessor_receiver(vm, ((word3 >> 16) & 0xFF) as u8, atom)
        || vm.frames.len() >= vm.heap.call_limit()
    {
    eval_own(vm, cells, word0, word3, recv, id, slot, is_pair)
#[allow(clippy::too_many_arguments)]
    recv: Value,
    if !allows_accessor_receiver(vm, ((word3 >> 16) & 0xFF) as u8, atom)
        || vm.frames.len() >= vm.heap.call_limit()
    {
    eval_proto(vm, cells, word0, word3, atom, recv, id, slot)
    if is_global(vm, object.as_object()?) {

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
pub(in super::super) fn fast_native_getter_tag(
    vm: &mut Vm,
    proto: ObjectId,
    atom: Atom,
) -> Option<u32> {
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
    aux: u32,
    id: ObjectId,
) -> Value {
    let kind = aux & 0xFF;
    if kind == IcKind::TypedLength as u32 {
        let word0 = super::header_word(cells, id, 0);
            return Value::EMPTY;
        }
        let proto = ObjectId::from_raw((word0 >> 32) as u32);
        let meta = aux >> 8;
        if meta != FAST_NATIVE_GETTER {
            let value = read_packed_view_len(vm, cells, meta, id, proto);
            if !value.is_empty() {
                return value;
            }
        }
    }
    if kind == IcKind::Megamorphic as u32 && aux >> 8 != 0 {
        let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    } else {
        Value::EMPTY
    }
}
