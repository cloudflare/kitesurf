// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline-cache population, slow property reads/writes, and metadata helpers.

use crate::atom::Atom;
use crate::builtins::function::FLAG_BOUND;
use crate::compiler::bytecode::{
    ChunkStorage, IcKind, InlineCache, Opcode, PicEntry, PicTable, decode_a, decode_c, decode_op,
};
use crate::error::ErrorKind;
use crate::heap::{FLAG_CTOR, ObjectKind, ObjHeader};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::ic::{Entered, Found, NO_HOLDER, describe, find, may_add, may_have_accessor, watch};
use super::call::{
    MethodSlotState, call_getter, closure_parts, enter_get, enter_get_direct, enter_getter,
    enter_set, enter_setter, find_plain,
};
use super::call_cold::is_private_atom;
use super::frame::METHOD_GET_DST;
use super::private_ops::{self, PrivateSite};
use super::prop_policy::{
    allows_accessor_receiver, allows_fast_transition, computes_properties, creates_on_first_use,
    dict_cache_allows, is_global, is_kind_computed_atom,
};
use super::upvalue;
use super::{OpResult, Vm};
use super::{exception, property};

const OVERFLOW_BIT: u32 = 1 << 31;
const SLOT_MASK: u32 = !OVERFLOW_BIT;
const PIC_CAPACITY: usize = 8;
// Fresh class prototypes can rebind a monomorphic method target a couple of times before
// alternating multi-prototype loops should demote to a prototype-constant read.
const PROTO_METHOD_MAX_REBINDS: u32 = 2;
mod elements;
pub(super) use elements::{get_elem_by_name, set_elem_by_name};
pub(crate) use elements::{get_elem_slow, set_elem_slow};
use elements::set_elsewhere;

pub(super) fn load_ic(vm: &Vm, chunk: ChunkId, index: usize) -> Option<InlineCache> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.ics.get(index).copied()
}

pub(super) fn store_ic(vm: &mut Vm, chunk: ChunkId, index: usize, cache: InlineCache) {
    if let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_verified_mut())
    {
        body.store_ic(index, cache);
    }
}

fn store_next(vm: &mut Vm, chunk: ChunkId, ic_index: usize, cache: InlineCache) -> InlineCache {
    store_ic(vm, chunk, ic_index, cache);
    cache
}

#[optimize(size)]
fn missing_ic(vm: &mut Vm, instr_pc: u32) -> OpResult {
    exception::throw(
        vm,
        instr_pc,
        ErrorKind::InternalError,
        "inline cache index out of range",
    )
}

#[derive(Clone, Copy)]
struct IcWrite {
    chunk: ChunkId,
    index: usize,
    cache: InlineCache,
}

impl IcWrite {
    fn store(self, vm: &mut Vm, cache: InlineCache) -> InlineCache {
        store_ic(vm, self.chunk, self.index, cache);
        cache
    }

    fn once(self, vm: &mut Vm, shape: ShapeId, slot_or_pic: u32, aux: u32) {
        if self.cache.kind() == IcKind::Uninitialized {
            let next = InlineCache::with_fields(self.cache.atom, shape, slot_or_pic, aux);
            self.store(vm, next);
        }
    }

    /// Stores an updated inline cache only when its shape or packed slot metadata changed.
    /// Avoids repeated writes when a live inherited method entry already satisfies the site.
    fn store_if_changed(self, vm: &mut Vm, prev: InlineCache, next: InlineCache) {
        if prev.slot_aux != next.slot_aux || prev.shape != next.shape {
            self.store(vm, next);
        }
    }
}

fn load_pic(vm: &Vm, chunk: ChunkId, index: u32) -> Option<PicTable> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.pics.get(index as usize).cloned()
}

fn store_pic(vm: &mut Vm, chunk: ChunkId, index: u32, table: &PicTable) {
    if let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_verified_mut())
    {
        body.store_pic(index, table);
    }
}

fn alloc_pic(vm: &mut Vm, chunk: ChunkId, table: &PicTable) -> Option<u32> {
    vm.chunks
        .get_mut(chunk)?
        .as_verified_mut()?
        .alloc_pic(table)
}

fn pack_kind(kind: IcKind) -> u32 {
    kind as u32
}

fn entry_kind(entry: &PicEntry) -> IcKind {
    IcKind::from_raw((entry.aux() & 0xFF) as u8)
}

fn make_entry(shape: ShapeId, slot_or_target: u32, aux: u32) -> PicEntry {
    PicEntry::new(shape, slot_or_target, aux)
}

/// Treats ProtoConst and ProtoMethod as one PIC shape case for in-place replacement.
/// Prevents duplicate entries when a shape demotes from cached target to prototype lookup.
fn is_proto_read_kind(kind: IcKind) -> bool {
    matches!(kind, IcKind::ProtoConst | IcKind::ProtoMethod)
}

/// One shape can need two entries: its objects differ in inline capacity, and a site that
/// reads an inherited value before shadowing it needs both the read and the addition.
fn same_case(existing: &PicEntry, entry: &PicEntry) -> bool {
    let a = entry_kind(existing);
    let b = entry_kind(entry);
    existing.shape() == entry.shape()
        && (a == b || (is_proto_read_kind(a) && is_proto_read_kind(b)))
}

pub(super) fn add_pic_entry(
    vm: &mut Vm,
    chunk: ChunkId,
    cache: InlineCache,
    entry: PicEntry,
) -> InlineCache {
    let current = if cache.kind() == IcKind::ProtoShortcut {
        make_entry(cache.shape, NO_HOLDER.0, pack_kind(IcKind::ProtoConst))
    } else if cache.kind() == IcKind::ProtoMethod {
        make_entry(
            cache.shape,
            cache.slot_or_pic(),
            pack_kind(IcKind::ProtoMethod),
        )
    } else {
        make_entry(cache.shape, cache.slot_or_pic(), cache.aux())
    };
    let single = match cache.kind() {
        // Starting over with a new table would leak one each time the site filled it again.
        // A full site stays full, and named reads go through the shared lookup instead.
        IcKind::Megamorphic => return cache,
        IcKind::Uninitialized
        | IcKind::HostDirect
        | IcKind::StringLength
        | IcKind::StringMember
        | IcKind::NumberMember
        | IcKind::OwnShortcut => true,
        IcKind::ProtoShortcut | IcKind::ProtoMethod => cache.shape == entry.shape(),
        IcKind::Polymorphic => false,
        _ => same_case(&current, &entry),
    };
    if single {
        return InlineCache::with_fields(
            cache.atom,
            entry.shape(),
            entry.slot_or_target,
            entry.aux(),
        );
    }
    let polymorphic = cache.kind() == IcKind::Polymorphic;
    let mut table = PicTable::default();
    if polymorphic {
        table = load_pic(vm, chunk, cache.slot_or_pic()).unwrap_or_default();
    } else {
        table.set_entry(0, current);
    }
    let len = table.len();
    let known = (0..len).position(|index| same_case(&table.entry(index), &entry));
    let position = known.unwrap_or(len);
    let mut next = cache;
    next.shape = ShapeId::EMPTY;
    if position >= PIC_CAPACITY {
        let named = u32::from(!is_kind_computed_atom(vm, cache.atom));
        next.set_slot_aux(0, pack_kind(IcKind::Megamorphic) | (named << 8));
        return next;
    }
    // A site often runs while objects are being filled, and sees their final shape last. That is
    // the one it goes on to meet, so the newest entry is the first one to be compared.
    table.insert_front(position, entry);
    if polymorphic {
        store_pic(vm, chunk, cache.slot_or_pic(), &table);
    } else {
        let Some(index) = alloc_pic(vm, chunk, &table) else {
            return cache;
        };
        next.set_slot_or_pic(index);
    }
    next.set_aux(pack_kind(IcKind::Polymorphic));
    next
}

pub(super) fn describe_own_get(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<(IcKind, u32, bool)> {
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    if slot.flags.is_accessor() {
        return None;
    }
    // Global bindings mirror the global object, and only the slow path updates both. A fast
    // write would leave the binding behind.
    let writable = slot.flags.is_writable() && !is_global(vm, id);
    let inline = slot.offset < u16::from(header.inline_cap);
    if inline {
        Some((IcKind::OwnInline, u32::from(slot.offset), writable))
    } else {
        Some((
            IcKind::OwnOverflow,
            u32::from(slot.offset) | OVERFLOW_BIT,
            writable,
        ))
    }
}

fn describe_get(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<PicEntry> {
    if let Some((kind, slot, writable)) = describe_own_get(vm, id, header, atom) {
        // `x = x + 1` reads and writes through one slot, so the read must record what the
        // write needs. Otherwise the write finds a filled slot it cannot use, every time.
        let aux = pack_kind(kind) | (u32::from(writable) << 8);
        return Some(make_entry(header.shape, slot, aux));
    }
    let own_acc_kind = allows_accessor_receiver(vm, header.kind.as_u8(), atom);
    if own_acc_kind
        && header.shape.is_dynamic()
        && !is_global(vm, id)
        && atom != vm.atom_prototype
        && !is_private_atom(atom)
        && let Some(slot) = vm.heap.shapes.lookup(header.shape, atom)
        && slot.flags.is_accessor()
    {
        let raw = property::read_own_slot(vm, id, header, slot.offset);
        let (getter, _) = property::read_shaped_accessor(vm, slot.flags, raw);
        if getter
            .as_object()
            .is_some_and(|g| vm.heap.kind_of(g) == ObjectKind::NativeFn)
        {
            return Some(make_entry(
                header.shape,
                u32::MAX,
                pack_kind(IcKind::Accessor),
            ));
        }
        let aux = pack_kind(IcKind::OwnAccessor)
            | if slot.flags.is_accessor_pair() {
                super::ic::OWN_ACCESSOR_PAIR_BIT
            } else {
                0
            };
        return Some(make_entry(header.shape, u32::from(slot.offset), aux));
    }
    if header.kind == ObjectKind::Array && header.shape != ShapeId::DICT && atom == Atom::LENGTH {
        let aux = pack_kind(IcKind::ArrayLength);
        return Some(make_entry(header.shape, 0, aux));
    }
    if atom == Atom::LENGTH
        && header.shape == ShapeId::EMPTY
        && property::is_integer_indexed(vm, id)
        && super::ic::typed_length_fill(vm, id)
    {
        let aux = pack_kind(IcKind::TypedLength);
        return Some(make_entry(header.shape, 0, aux));
    }
    if header.shape == ShapeId::DICT {
        if !dict_cache_allows(header.kind.as_u8()) {
            return None;
        }
        let by_kind = header.kind != ObjectKind::Ordinary || header.elements.is_some();
        if is_private_atom(atom) || (by_kind && is_kind_computed_atom(vm, atom)) {
            return None;
        }
        let kind = match find(vm, id, atom)? {
            Found::Data(_) => IcKind::Dictionary,
            Found::Accessor(_) => IcKind::Accessor,
        };
        let slot = if kind == IcKind::Accessor {
            u32::MAX
        } else {
            0
        };
        return Some(make_entry(ShapeId::DICT, slot, pack_kind(kind)));
    }
    if header.kind == ObjectKind::Proxy || property::shape_has_prop(vm, header.shape, atom) {
        return None;
    }
    if creates_on_first_use(vm, header, atom) {
        return None;
    }
    let proto = header.proto?;
    let (kind, holder, offset) = describe(vm, proto, atom)?;
    if kind == IcKind::Accessor
        && let Some(tag) = super::ic::fast_native_getter_tag(vm, proto, atom)
    {
        return Some(make_entry(
            header.shape,
            0,
            pack_kind(IcKind::TypedLength) | (tag << 8),
        ));
    }
    // A function shares its shape with other objects until something asks for one of these. The
    // site would then find the property of a prototype, or none, where the function has its own.
    let created_later = atom == Atom::NAME || atom == Atom::PROTOTYPE;
    if created_later && kind == IcKind::ProtoConst {
        return None;
    }
    let aux = pack_kind(kind) | (u32::from(offset) << 8);
    Some(make_entry(header.shape, holder.0, aux))
}

#[derive(PartialEq, Eq)]
enum SetTry {
    Hit,
    Miss,
    Stop,
}

#[allow(clippy::too_many_arguments)]
fn try_set_entry(
    vm: &mut Vm,
    kind: IcKind,
    aux: u32,
    slot_or_target: u32,
    id: ObjectId,
    header: ObjHeader,
    value: Value,
    atom: Atom,
    defines: bool,
) -> SetTry {
    match kind {
        // A read can fill the entry for a property that must not be written.
        // The first metadata bit says whether this one may be.
        IcKind::OwnInline | IcKind::OwnOverflow if (aux >> 8) & 1 != 0 => {
            let offset = (slot_or_target & SLOT_MASK) as u16;
            if property::read_own_slot(vm, id, header, offset).to_bits() == value.to_bits() {
                return SetTry::Hit;
            }
            if property::write_own_slot(vm, id, offset, value).is_ok() {
                property::bump_proto_if_needed(vm, id);
                SetTry::Hit
            } else {
                SetTry::Miss
            }
        }
        IcKind::TransitionInline => {
            let next_shape = ShapeId(slot_or_target);
            let offset = (aux >> 8) as u16;
            if header.flags & crate::heap::FLAG_EXTENSIBLE == 0
                || offset >= u16::from(header.inline_cap)
            {
                return SetTry::Miss;
            }
            if !allows_fast_transition(vm, header.kind, header.flags, atom)
                || (!defines && !may_add(vm, header.proto, atom))
            {
                return SetTry::Stop;
            }
            let mut next_header = header;
            next_header.shape = next_shape;
            vm.heap.set_header(id, &next_header);
            if vm.heap.set_inline(id, offset as u8, value) {
                property::bump_proto_if_needed(vm, id);
                SetTry::Hit
            } else {
                SetTry::Miss
            }
        }
        _ => SetTry::Miss,
    }
}

pub(super) fn is_strict_frame(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::frame::FRAME_IS_STRICT))
}

#[optimize(size)]
fn sync_global_write_if(vm: &mut Vm, target: Value, atom: Atom, value: Value) {
    if super::ext::is_global_object(vm, target) {
        super::ext::sync_global_write(vm, atom, value);
    }
}

fn populate_set_ic(
    vm: &mut Vm,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    before_shape: ShapeId,
    before_inline: u8,
    id: ObjectId,
) -> InlineCache {
    let header = vm.heap.header(id);
    let atom = cache.atom;
    // A new property of the global object is also a new binding, which only the slow path makes.
    // No other object has a shape like it, so it is enough not to remember any for this one.
    let can_add = vm.global_object != Some(id)
        && header.shape.is_dynamic()
        && header.flags & crate::heap::FLAG_IS_PROTO == 0
        && !is_private_atom(atom)
        && vm.atoms.resolve(atom) != Some("__proto__")
        && super::property_cold::atom_index(vm, atom).is_none();
    if can_add && let Some(shape) = vm.heap.shapes.shape(header.shape) {
        let slot = shape.last_slot();
        let added = shape.parent() == Some(before_shape)
            && shape.last_atom() == atom
            && slot.flags == PropertyFlags::DEFAULT;
        let kind = if slot.offset < u16::from(before_inline) {
            Some(IcKind::TransitionInline)
        } else if matches!(header.kind, ObjectKind::Ordinary | ObjectKind::Array) {
            Some(IcKind::TransitionOverflow)
        } else {
            None
        };
        if added && let Some(kind) = kind {
            let aux = pack_kind(kind) | (u32::from(slot.offset) << 8);
            let entry = make_entry(before_shape, header.shape.0, aux);
            let next = add_pic_entry(vm, chunk, cache, entry);
            return store_next(vm, chunk, ic_index, next);
        }
    }
    if let Some((kind, slot, writable)) = describe_own_get(vm, id, header, atom) {
        let aux = pack_kind(kind) | (u32::from(writable) << 8);
        let mono = cache.kind() == IcKind::Uninitialized
            || (cache.kind() == IcKind::TransitionInline && cache.shape == before_shape);
        if mono {
            let next = InlineCache::with_fields(cache.atom, header.shape, slot, aux);
            return store_next(vm, chunk, ic_index, next);
        }
        let entry = make_entry(header.shape, slot, aux);
        let next = add_pic_entry(vm, chunk, cache, entry);
        return store_next(vm, chunk, ic_index, next);
    }
    let stored =
        property::own_private(vm, id, atom).is_some_and(|(flags, _, _)| !flags.is_accessor());
    if !stored
        && atom != Atom::LENGTH
        && vm.global_object != Some(id)
        && let Some(entry) = describe_get(vm, id, header, atom).filter(|entry| {
            entry_kind(entry) == IcKind::Accessor
                || (entry_kind(entry) == IcKind::OwnAccessor
                    && entry.aux() & super::ic::OWN_ACCESSOR_PAIR_BIT != 0)
        })
    {
        let next = add_pic_entry(vm, chunk, cache, entry);
        return store_next(vm, chunk, ic_index, next);
    }
    if header.shape == ShapeId::DICT
        && dict_cache_allows(header.kind.as_u8())
        && vm.global_object != Some(id)
        && let Some(entry) = property::own_private(vm, id, atom)
        && !entry.0.is_accessor()
        && entry.0.is_writable()
    {
        let next =
            InlineCache::with_fields(cache.atom, ShapeId::DICT, 0, pack_kind(IcKind::Dictionary));
        return store_next(vm, chunk, ic_index, next);
    }
    cache
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn prop_ic_common(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: Option<ChunkId>,
    ic_index: usize,
    obj: Value,
    instr_pc: u32,
    dest: u16,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
    // Getters can read each other without a single call, and setters can assign to each other.
    vm.safe_point(host);
    let chunk = match chunk {
        Some(chunk) => chunk,
        None => match vm.top_frame() {
            Some(frame) => frame.chunk(),
            None => return OpResult::Unhandled,
        },
    };
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return missing_ic(vm, instr_pc);
    };
    if let Some(site) = PrivateSite::of(cache, chunk, ic_index, instr_pc) {
        let private_dest = (dest < METHOD_GET_DST).then_some(dest as u8);
        return private_ops::read(vm, host, site, obj, private_dest);
    }
    if let Some(id) = obj.as_object()
        && let (ObjectKind::Proxy, payload) = vm.heap.kind_payload_of(id)
        && let Some(result) = enter_get_direct(vm, obj, payload, cache.atom, dest, instr_pc + 1)
    {
        return result;
    }
    if cache.atom == Atom::PROTOTYPE
        && let Some(id) = obj.as_object()
        && let header = vm.heap.header(id)
        && header.kind == ObjectKind::Closure
        && header.shape == ShapeId::EMPTY
        && header.flags & crate::builtins::object::CLOSURE_META_FLAG == 0
        && let Some(proto_val) = upvalue::read_unmaterialized_prototype(vm, id, header)
    {
        return OpResult::Value(proto_val);
    }
    let entered = if may_have_accessor(cache.aux()) {
        match enter_getter(vm, host, cache, obj, dest, instr_pc, chunk, ic_index) {
            Entered::Entered => return OpResult::Caught,
            Entered::Done(result) => return result,
            other => other,
        }
    } else {
        Entered::Absent
    };
    get_prop_ic_with(
        vm,
        host,
        chunk,
        ic_index,
        cache,
        obj,
        instr_pc,
        entered,
        Some(dest),
    )
}

/// Reads a property for `GetPropIc`. A getter may have become the top frame, and `Caught` lets
/// the loop continue there.
#[inline(always)]
pub(crate) fn read_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    obj: Value,
    pc: u32,
) -> OpResult {
    prop_ic_common(
        vm,
        host,
        None,
        usize::from(decode_c(word)),
        obj,
        pc,
        u16::from(decode_a(word)),
    )
}

pub(crate) fn get_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    obj: Value,
    pc: u32,
    dest: u16,
) -> OpResult {
    prop_ic_common(vm, host, Some(chunk), ic_index, obj, pc, dest)
}

/// Caches own object methods on String.prototype / Number.prototype directly in the IC slot.
/// Prototype writes and object-freeing sweeps bump the epoch and force a refill.
fn fill_primitive_member(
    vm: &mut Vm,
    cache: InlineCache,
    kind: IcKind,
    obj: Value,
    value: Value,
) -> InlineCache {
    let mut next = cache;
    next.shape = ShapeId::EMPTY;
    next.set_slot_aux(0, pack_kind(kind));
    let start = if obj.is_string() {
        vm.intrinsics.string_proto
    } else {
        vm.intrinsics.number_proto
    };
    let (Some(start), Some(callee)) = (start, value.as_object()) else {
        return next;
    };
    let header = vm.heap.header(start);
    if computes_properties(header) || is_global(vm, start) {
        return next;
    }
    if let Some((flags, own_val, _)) = property::own_private(vm, start, cache.atom)
        && !flags.is_accessor()
        && own_val.to_bits() == value.to_bits()
    {
        watch(vm, start, Some(start));
        let epoch = vm.fresh_global_proto_epoch_u32();
        debug_assert_ne!(epoch, u32::MAX);
        next.shape = ShapeId(epoch);
        let sc = super::call::native_shortcut_id(vm, callee);
        let sc_byte = if sc == 0 {
            u32::from(vm.heap.kind_of(callee) == ObjectKind::NativeFn)
        } else if (2..=255).contains(&sc) && sc != super::call::SHORTCUT_FN_CALL {
            sc
        } else {
            0
        };
        let aux = pack_kind(kind) | (1 << 8) | (sc_byte << 16);
        next.set_slot_aux(callee.raw(), aux);
    }
    next
}

fn primitive_member_kind(vm: &Vm, obj: Value, atom: Atom) -> Option<IcKind> {
    if is_kind_computed_atom(vm, atom) {
        return None;
    }
    if obj.is_string() {
        return Some(IcKind::StringMember);
    }
    obj.is_number().then_some(IcKind::NumberMember)
}

fn demote_method_entry(fresh: InlineCache, header: ObjHeader, entry: PicEntry) -> PicEntry {
    let demote = fresh.kind() == IcKind::ProtoShortcut
        && fresh.shape == header.shape
        && entry_kind(&entry) == IcKind::ProtoConst;
    if demote {
        make_entry(header.shape, NO_HOLDER.0, pack_kind(IcKind::ProtoConst))
    } else {
        entry
    }
}

/// Populates a ProtoMethod target for a method site and handles multi-prototype demotion.
/// Returns the unchanged cache while the callee chunk is still lazy or already recorded.
#[cold]
#[inline(never)]
fn cache_proto_method(
    vm: &mut Vm,
    chunk: ChunkId,
    fresh: InlineCache,
    header: ObjHeader,
    entry: PicEntry,
    value: Value,
) -> Option<InlineCache> {
    if entry_kind(&entry) != IcKind::ProtoConst
        || computes_properties(header)
        || fresh.kind() == IcKind::Megamorphic
    {
        return None;
    }
    let proto = header.proto?;
    let code_epoch = vm.chunks.evictions();
    if code_epoch == u32::MAX {
        return None;
    }
    let mut mono_rebinds: Option<u32> = None;
    if fresh.kind() == IcKind::ProtoMethod && fresh.shape == header.shape {
        match vm.call_cache.method_slot_state(
            fresh.slot_or_pic() as usize,
            fresh.atom,
            header.shape,
            proto,
            vm.heap.shapes.global_proto_epoch_u32(),
            code_epoch,
        ) {
            MethodSlotState::SameLive => return Some(fresh),
            MethodSlotState::OtherLiveProto => {
                let rebinds = fresh.aux_meta();
                if rebinds >= PROTO_METHOD_MAX_REBINDS {
                    return None;
                }
                mono_rebinds = Some(rebinds + 1);
            }
            MethodSlotState::StaleOrEvicted => {
                mono_rebinds = Some(fresh.aux_meta());
            }
        }
    } else if fresh.kind() == IcKind::ProtoConst && fresh.shape == header.shape {
        return None;
    } else if fresh.kind() == IcKind::Polymorphic {
        let table = load_pic(vm, chunk, fresh.slot_or_pic())?;
        for index in 0..table.len() {
            let e = table.entry(index);
            if e.shape() != header.shape {
                continue;
            }
            match entry_kind(&e) {
                IcKind::ProtoConst => return None,
                IcKind::ProtoMethod => {
                    match vm.call_cache.method_slot_state(
                        e.slot_or_target as usize,
                        fresh.atom,
                        header.shape,
                        proto,
                        vm.heap.shapes.global_proto_epoch_u32(),
                        code_epoch,
                    ) {
                        MethodSlotState::SameLive => return Some(fresh),
                        MethodSlotState::OtherLiveProto => return None,
                        MethodSlotState::StaleOrEvicted => {}
                    }
                    break;
                }
                _ => continue,
            }
        }
    }
    let callee_id = value.as_object()?;
    let slot = if Some(callee_id) == vm.intrinsics.function_apply
        && header.kind == ObjectKind::Closure
        && header.flags & (FLAG_CTOR | FLAG_BOUND) == 0
    {
        watch(vm, proto, None);
        let proto_epoch = vm.fresh_global_proto_epoch_u32();
        let code_epoch = vm.chunks.evictions();
        if code_epoch == u32::MAX {
            return None;
        }
        vm.call_cache.record_apply_method(
            header.shape,
            proto,
            fresh.atom,
            proto_epoch,
            code_epoch,
            callee_id,
        )
    } else {
        let (_, callee_chunk, marks) = closure_parts(vm, callee_id)?;
        if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
            return None;
        }
        match vm.chunks.get(callee_chunk).map(|c| &c.storage) {
            Some(ChunkStorage::Lazy(_)) => return Some(fresh),
            Some(ChunkStorage::Resident(body)) if body.lazy_id().is_none() => {}
            _ => return None,
        }
        let target = find_plain(vm, callee_id)?;
        watch(vm, proto, None);
        let proto_epoch = vm.fresh_global_proto_epoch_u32();
        let code_epoch = vm.chunks.evictions();
        if code_epoch == u32::MAX {
            return None;
        }
        vm.call_cache.record_method(
            header.shape,
            proto,
            fresh.atom,
            proto_epoch,
            code_epoch,
            target,
        )
    };
    if let Some(rebinds) = mono_rebinds {
        let aux = pack_kind(IcKind::ProtoMethod) | (rebinds << 8);
        return Some(InlineCache::with_fields(
            fresh.atom,
            header.shape,
            slot,
            aux,
        ));
    }
    let pm_entry = make_entry(header.shape, slot, pack_kind(IcKind::ProtoMethod));
    Some(add_pic_entry(vm, chunk, fresh, pm_entry))
}

fn cache_method_shortcut(
    vm: &mut Vm,
    fresh: InlineCache,
    id: ObjectId,
    header: ObjHeader,
    entry: PicEntry,
    value: Value,
) -> Option<InlineCache> {
    let callee_id = value.as_object()?;
    let mut sc = super::call::native_shortcut_id(vm, callee_id);
    if !(2..=255).contains(&sc) {
        return None;
    }
    if sc == super::call::SHORTCUT_FN_CALL && header.kind == ObjectKind::NativeFn {
        sc = super::call::SHORTCUT_FN_CALL_NATIVE;
    }
    let kind = entry_kind(&entry);
    if kind == IcKind::ProtoConst {
        let proto = header.proto?;
        let cached_proto = ((fresh.slot_aux >> 16) & 0xFFFF) as u32;
        let same = fresh.kind() == IcKind::Uninitialized
            || (fresh.kind() == IcKind::ProtoShortcut
                && fresh.shape == header.shape
                && cached_proto == proto.raw());
        if !same || proto.raw() > u16::MAX as u32 || !vm.intrinsics.is_rooted_proto(proto) {
            return None;
        }
        watch(vm, proto, None);
        let aux = pack_kind(IcKind::ProtoShortcut) | (sc << 8) | (proto.raw() << 16);
        let epoch = vm.fresh_proto_write_epoch();
        debug_assert_ne!(epoch, u32::MAX);
        return Some(InlineCache::with_fields(
            fresh.atom,
            header.shape,
            epoch,
            aux,
        ));
    }
    if kind == IcKind::Dictionary && !dict_cache_allows(header.kind.as_u8()) {
        return None;
    }
    let is_own = matches!(
        kind,
        IcKind::OwnInline | IcKind::OwnOverflow | IcKind::Dictionary
    );
    let same = fresh.kind() == IcKind::Uninitialized
        || (fresh.kind() == IcKind::OwnShortcut && fresh.shape.0 == id.raw());
    if !is_own || !same || !vm.intrinsics.is_rooted_static(id) {
        return None;
    }
    watch(vm, id, None);
    let aux = pack_kind(IcKind::OwnShortcut) | (sc << 8);
    let epoch = vm.fresh_proto_write_epoch();
    debug_assert_ne!(epoch, u32::MAX);
    Some(InlineCache::with_fields(
        fresh.atom,
        ShapeId(id.raw()),
        epoch,
        aux,
    ))
}

/// Stores the warmed method cache after shortcut or inherited-method population.
/// Falls back to a demoted prototype read when another live prototype owns the shape.
#[allow(clippy::too_many_arguments)]
fn store_method_read(
    vm: &mut Vm,
    chunk: ChunkId,
    ic: IcWrite,
    fresh: InlineCache,
    id: ObjectId,
    header: ObjHeader,
    entry: PicEntry,
    value: Value,
    for_method: bool,
) {
    let fallback = demote_method_entry(fresh, header, entry);
    let next = if for_method {
        cache_method_shortcut(vm, fresh, id, header, entry, value)
            .or_else(|| cache_proto_method(vm, chunk, fresh, header, entry, value))
    } else {
        None
    };
    let next = match next {
        Some(next) => next,
        None => add_pic_entry(vm, chunk, fresh, fallback),
    };
    ic.store_if_changed(vm, fresh, next);
}

#[allow(clippy::too_many_arguments)]
fn get_prop_ic_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    obj: Value,
    instr_pc: u32,
    entered: Entered,
    dest: Option<u16>,
) -> OpResult {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::ReadMiss);
    let ic = IcWrite {
        chunk,
        index: ic_index,
        cache,
    };
    let for_method = dest.is_some_and(|d| d >= METHOD_GET_DST);
    if let Some(id) = obj.as_string()
        && cache.atom == Atom::LENGTH
    {
        if super::ic::is_own(cache.aux()) {
            let entry = make_entry(ShapeId::EMPTY, 0, pack_kind(IcKind::StringLength));
            let next = add_pic_entry(vm, chunk, cache, entry);
            ic.store(vm, next);
        } else {
            ic.once(vm, ShapeId::EMPTY, 0, pack_kind(IcKind::StringLength));
        }
        let length = vm.heap.strings.len(id);
        return OpResult::Value(Value::from_number(f64::from(length)));
    }
    let id = obj.as_object();
    if let Some(id) = id {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            ic.once(vm, header.shape, 0, pack_kind(IcKind::HostDirect));
            return match host.host_get_prop(vm, header.host_handle(), obj, cache.atom) {
                Ok(value) => OpResult::Value(value),
                Err(error) => exception::raise_error(vm, instr_pc, error),
            };
        }
        if header.kind == ObjectKind::Proxy
            && let Some(result) = enter_get(vm, obj, cache.atom, dest, instr_pc + 1)
        {
            return result;
        }
        if cache.atom == Atom::LENGTH
            && let Some(length) = super::upvalue::unasked_length(vm, header)
        {
            ic.once(vm, ShapeId::EMPTY, 0, pack_kind(IcKind::TypedLength));
            return OpResult::Value(length);
        }
        if let Entered::Failed(getter) = entered {
            return call_getter(vm, host, getter, obj, instr_pc);
        }
    }
    match property::get_property(vm, host, obj, cache.atom) {
        Ok(value) => {
            if let Some(id) = id {
                let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
                let header = vm.heap.header(id);
                if let Some(entry) = describe_get(vm, id, header, fresh.atom) {
                    store_method_read(vm, chunk, ic, fresh, id, header, entry, value, for_method);
                }
            } else if let Some(kind) = primitive_member_kind(vm, obj, cache.atom)
                && (cache.kind() == IcKind::Uninitialized || cache.kind() == kind)
            {
                let next = fill_primitive_member(vm, cache, kind, obj, value);
                store_ic(vm, chunk, ic_index, next);
            }
            OpResult::Value(value)
        }
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

#[inline(always)]
pub(crate) fn set_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    target: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
    vm.safe_point(host);
    let Some(frame) = vm.top_frame() else {
        return OpResult::Unhandled;
    };
    let chunk = frame.chunk();
    let ic_index = usize::from(decode_c(word));
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return missing_ic(vm, instr_pc);
    };
    let defines = decode_op(word) == Opcode::DefinePropIc;
    if !defines
        && cache.atom == Atom::LENGTH
        && let Some(id) = target.as_object()
        && let Some(new_len) = value.as_i32()
        && new_len >= 0
        && property::array_set_length::shrink_dense_array_fast(vm, id, new_len as u32)
    {
        return OpResult::Value(Value::TRUE);
    }
    if let Some(site) = PrivateSite::of(cache, chunk, ic_index, instr_pc) {
        return match defines {
            true => private_ops::define(vm, site, target, value),
            false => private_ops::write(vm, host, site, target, value),
        };
    }
    let strict = is_strict_frame(vm);
    // A definition replaces an accessor, but it can share its cache with an assignment.
    let entered = if !defines && may_have_accessor(cache.aux()) {
        match enter_setter(vm, cache, target, value, instr_pc, chunk, ic_index) {
            Entered::Entered => return OpResult::Caught,
            other => other,
        }
    } else {
        Entered::Absent
    };
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::WriteMiss);
    let target_id = target.as_object();
    let in_place = !defines || elements::defines_in_place(vm, target, cache.atom);
    if defines && !in_place {
        let key = property::atom_key_value(vm, cache.atom);
        let flags = PropertyFlags::DEFAULT.0;
        return match super::reflect_api::define_member(vm, host, target, key, value, flags) {
            Ok(()) => OpResult::Value(Value::TRUE),
            Err(error) => exception::raise_error(vm, instr_pc, error),
        };
    }
    if let Some(id) = target_id {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Proxy
            && let Some(result) = enter_set(vm, target, cache.atom, value, instr_pc + 1)
        {
            return result;
        }
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) {
            return set_elsewhere(vm, host, (chunk, ic_index), cache, target, value, instr_pc);
        }
        if !defines
            && cache.atom == Atom::PROTOTYPE
            && header.kind == ObjectKind::Closure
            && header.flags & crate::builtins::object::CLOSURE_META_FLAG == 0
            && super::upvalue::assign_unmaterialized_prototype(vm, id, header, value)
        {
            return OpResult::Value(Value::TRUE);
        }
        if !defines
            && let Entered::Failed(setter) = entered
            && property::is_callable(vm, setter)
        {
            return match vm.call_value(setter, target, &[value], host) {
                Ok(_) => OpResult::Value(Value::TRUE),
                Err(error) => exception::raise_error(vm, instr_pc, error),
            };
        }
        let hit = if cache.kind() != IcKind::Polymorphic {
            if cache.shape != header.shape {
                false
            } else {
                let result = try_set_entry(
                    vm,
                    cache.kind(),
                    cache.aux(),
                    cache.slot_or_pic(),
                    id,
                    header,
                    value,
                    cache.atom,
                    defines,
                );
                result == SetTry::Hit
            }
        } else if let Some(table) = load_pic(vm, chunk, cache.slot_or_pic()) {
            let mut hit = false;
            for (index, &shape_aux) in table.shape_aux.iter().enumerate() {
                if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
                    break;
                }
                if ShapeId(shape_aux as u32) != header.shape {
                    continue;
                }
                let aux = (shape_aux >> 32) as u32;
                let result = try_set_entry(
                    vm,
                    IcKind::from_raw((aux & 0xFF) as u8),
                    aux,
                    table.slot_or_target[index],
                    id,
                    header,
                    value,
                    cache.atom,
                    defines,
                );
                match result {
                    SetTry::Hit => {
                        hit = true;
                        break;
                    }
                    SetTry::Stop => break,
                    SetTry::Miss => {}
                }
            }
            hit
        } else {
            false
        };
        if hit {
            sync_global_write_if(vm, target, cache.atom, value);
            return OpResult::Value(Value::TRUE);
        }
        let before_shape = header.shape;
        let before_inline = header.inline_cap;
        vm.heap.shapes.prepare_named(before_shape, cache.atom);
        let write = if defines {
            property::define_data_property(vm, host, id, cache.atom, value, PropertyFlags::DEFAULT)
        } else {
            property::set_property(vm, host, target, cache.atom, value, strict)
        };
        let result = match write {
            Ok(result) => result,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        if result {
            sync_global_write_if(vm, target, cache.atom, value);
            let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
            let _ = populate_set_ic(vm, chunk, ic_index, fresh, before_shape, before_inline, id);
        }
        return OpResult::Value(if result { Value::TRUE } else { Value::FALSE });
    }
    match property::set_property(vm, host, target, cache.atom, value, strict) {
        Ok(true) => {
            sync_global_write_if(vm, target, cache.atom, value);
            OpResult::Value(Value::TRUE)
        }
        Ok(false) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

#[cfg(test)]
mod tests {
    /// Runs `body` for every ordered pair of ways to build `{ p: 1, q: 2 }`.
    use alloc::format;
    use alloc::string::String;

    fn for_each_pair(body: &str) -> String {
        let source = format!(
            "(() => {{ 'use strict'; \
             const make = [() => ({{ p: 1, q: 2 }}), () => ({{ ...{{ p: 1, q: 2 }} }}), \
                 () => {{ const o = {{}}; o.p = 1; o.q = 2; return o }}, \
                 () => Object.assign({{}}, {{ p: 1, q: 2 }}), () => JSON.parse('{{\"p\":1,\"q\":2}}'), \
                 () => {{ const {{ ...o }} = {{ p: 1, q: 2 }}; return o }}, \
                 () => new (class {{ p = 1; q = 2 }})]; \
             const bad = []; \
             make.forEach((a, i) => make.forEach((b, j) => {{ \
                 const got = (() => {{ {body} }})(); if (got !== 'ok') bad.push([i, j, got]) }})); \
             return bad.join(';') }})()"
        );
        crate::eval_fresh(&source).expect("eval")
    }

    #[test]
    fn cached_reads_find_slots_in_objects_built_another_way() {
        // A fresh function has an empty cache; `z` first makes the second one polymorphic.
        let reads = "const get = eval('(o) => o.p * 10 + o.q'); WARM get(a()); get(a()); \
                     const got = [get(b()), get(b()), get(a())].join(); \
                     return got === '12,12,12' ? 'ok' : got";
        assert_eq!(for_each_pair(&reads.replace("WARM", "")), "");
        assert_eq!(
            for_each_pair(&reads.replace("WARM", "get({ z: 0, p: 0, q: 0 });")),
            ""
        );
    }

    #[test]
    fn cached_writes_find_slots_in_objects_built_another_way() {
        let writes = "const set = eval('(o, v) => { o.p = v; o.q = v + 1 }'); WARM \
                      const x = a(), y = b(); set(x, 3); set(x, 4); set(y, 5); set(y, 6); \
                      const got = JSON.stringify([x, y]); \
                      return got === '[{\"p\":4,\"q\":5},{\"p\":6,\"q\":7}]' ? 'ok' : got";
        assert_eq!(for_each_pair(&writes.replace("WARM", "")), "");
        assert_eq!(
            for_each_pair(&writes.replace("WARM", "set({ z: 0, p: 0, q: 0 }, 1);")),
            ""
        );
    }

    #[test]
    fn cached_additions_respect_objects_that_cannot_grow() {
        let source = "(() => { const add = (o) => { o.p = 1 }; \
            for (let i = 0; i < 3; i++) { add({ a: 1 }); add({ b: 1 }) } \
            const out = []; \
            for (const o of [{ a: 1 }, { ...{ b: 1 } }]) { Object.preventExtensions(o); add(o); \
                out.push(JSON.stringify(o)) } \
            return out.join() })()";
        assert_eq!(
            crate::eval_fresh(source).expect("eval"),
            "{\"a\":1},{\"b\":1}"
        );
    }
}
