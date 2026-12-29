//! shape. All sites share these tables, keyed by prototype or shape and name, instead of
//! growing their own.
use crate::vm::Vm;
use crate::vm::prop_policy::{
    computes_properties, creates_on_first_use, dict_cache_allows, is_global, is_kind_computed_atom,
};
/// The prototype, shape and addition sets share one hash and this many entries each.
pub(super) const SET_BITS: u32 = 11;
pub(super) const PROTO_ENTRIES: usize = 1 << SET_BITS;
pub(super) const SHAPE_ENTRIES: usize = PROTO_ENTRIES;
pub(super) const ADDITION_ENTRIES: usize = PROTO_ENTRIES;
pub(crate) const NATIVE_DV_BYTE_LENGTH: u16 = 1;
pub(crate) const NATIVE_AB_BYTE_LENGTH: u16 = 2;
pub(crate) const NATIVE_MAP_SIZE: u16 = 3;
pub(crate) const NATIVE_SET_SIZE: u16 = 4;
/// A stateless native getter cached beside JS accessors, so host getters (Drop-V8 DOM) enter
/// the same table. `callee` is checked for identity and `magic` picks the handler.
pub(crate) struct NativeAccessor {
    pub(crate) callee: ObjectId,
    pub(crate) magic: u16,
}

/// What a cached accessor runs: a JS closure target, or a stateless native getter.
#[derive(Clone, Copy)]
pub(crate) enum FastTarget {
    Js(crate::vm::call::Target),
    Native(NativeAccessor),
}

/// The JS closure target of a cached accessor entry, or `None` for a native or empty one.
#[inline(always)]
pub(super) fn js_target(target: Option<FastTarget>) -> Option<crate::vm::call::Target> {
    match target {
        Some(FastTarget::Js(target)) => Some(target),
        _ => None,
    }
}

/// One pre-resolved accessor for reads and writes: skips dict/proto lookups and `find_plain`.
/// Packs 24-bit `code_epoch` with 8-bit `flags` and trivial tag into one cache line.
#[derive(Clone, Copy)]
pub(super) struct AccessorEntry {
    pub(super) target: Option<FastTarget>,

/// What a prototype lookup answered: a value, an absent property, an accessor pair, or the
/// typed-array `length` marker. One table keeps every answer in one cache line.
#[derive(Clone, Copy)]
pub(crate) enum ProtoPayload {
    Data(Value),
    Missing,
    Accessor(Accessor),
    TypedLength,
}

    /// bucket. Values on the first prototype use its own bucket, so unrelated writes spare them.
    /// Marks the typed-array `length` marker that sits beside the accessor it reads through.
    typed: bool,
pub(super) struct ProtoEntry {
    value: ProtoPayload,
#[derive(Clone, Copy)]
    epoch: u32,
}
impl Addition {
    const EMPTY: Self = Self {
        epoch: 0,
    };
}
        typed: false,
impl ProtoEntry {
        value: ProtoPayload::Missing,
/// and the table would otherwise be copied each time. Tables are allocated on first insert.
    pub(super) proto: Option<Box<[ProtoEntry; PROTO_ENTRIES]>>,
    additions: Option<Box<[Addition; ADDITION_ENTRIES]>>,
    pub(super) root_additions: Option<Box<[Addition; ROOT_ADDITIONS]>>,
    pub(super) shapes: Option<Box<[Place; SHAPE_ENTRIES]>>,
    pub(crate) proxy_traps: Option<
        Box<[crate::builtins::proxy::ProxyTrapEntry; crate::builtins::proxy::PROXY_TRAP_SLOTS]>,
    >,
    pub(super) getters: Option<Box<[AccessorEntry; GETTERS]>>,
fn table<T: Copy, const N: usize>(slot: &mut Option<Box<[T; N]>>, empty: T) -> &mut [T; N] {
    slot.get_or_insert_with(|| {
        vec![empty; N]
            .into_boxed_slice()
            .try_into()
            .ok()
            .expect("fixed table length")
    })
}
pub(super) fn getters_mut(vm: &mut Vm) -> &mut [AccessorEntry; GETTERS] {
    table::<AccessorEntry, GETTERS>(&mut vm.proto_cache.getters, AccessorEntry::EMPTY)
/// Clears a table that was allocated already and leaves a missing one missing.
fn clear_table<T: Copy, const N: usize>(slot: &mut Option<Box<[T; N]>>, empty: T) {
    if let Some(entries) = slot.as_deref_mut() {
        entries.fill(empty);
    }
}
            proto: None,
            additions: None,
            shapes: None,
            proxy_traps: None,
            getters: None,
    pub(crate) fn new() -> Self {
    }
        clear_table(&mut self.proto, ProtoEntry::EMPTY);
        clear_table(&mut self.additions, Addition::EMPTY);
        clear_table(&mut self.shapes, Place::EMPTY);
        clear_table(
            &mut self.proxy_traps,
            crate::builtins::proxy::ProxyTrapEntry::EMPTY,
        );
        clear_table(&mut self.getters, AccessorEntry::EMPTY);
        self.proto.is_none()
            && self.shapes.is_none()
    /// Every table is a pure cache invalidated by epochs, so a clone starts empty.
        Self::empty()
/// The 2-way set index of `(id, atom)` for a table of `N` entries.
#[inline(always)]
fn set_base(id: u32, atom: Atom, mask: usize) -> usize {
    index_of(id, atom) & mask & !1
}
#[inline(always)]
    (mixed >> (u32::BITS - INDEX_BITS)) as usize
}
    let index = set_base(shape.0, atom, SHAPE_ENTRIES - 1);
    if let Some(places) = vm.proto_cache.shapes.as_deref() {
    let places = table::<Place, SHAPE_ENTRIES>(&mut vm.proto_cache.shapes, Place::EMPTY);
    let places = vm.proto_cache.shapes.as_deref()?;
    let index = set_base(shape.0, atom, SHAPE_ENTRIES - 1);
/// Probes both ways of the 2-way prototype set for `(start, atom)`. `typed` selects the
/// typed-array `length` marker instead of the property answer it sits beside.
fn probe_entry(vm: &Vm, start: ObjectId, atom: Atom, typed: bool) -> Option<(Key, ProtoPayload)> {
    let entries = vm.proto_cache.proto.as_deref()?;
    let subj = subject(start.raw(), atom);
    let index = set_base(start.raw(), atom, PROTO_ENTRIES - 1);
        let entry = &entries[way];
        if entry.key.subject == subj
            && entry.key.typed == typed
            && entry.key.epoch == epoch(vm, start, entry.key.above)
        {
            return Some((entry.key, entry.value));
    let (key, payload) = probe_entry(vm, start, atom, false)?;
    match payload {
        ProtoPayload::Accessor(accessor)
            if accessor.getter.to_bits() != accessor.setter.to_bits() =>
        {
            Some((accessor.getter, key.above))
        }
        _ => None,
    }
    getters: &[AccessorEntry],
    let code_epoch = vm.chunks.evictions();
            return js_target(entry.target);
fn getter_entry_live(vm: &Vm, entry: &AccessorEntry) -> bool {
    if entry.subject == 0 || entry.code_epoch() != vm.chunks.evictions() {
    getters: &[AccessorEntry],
        || entry.code_epoch() != vm.chunks.evictions()
    js_target(entry.target)
    if vm.chunks.evictions() > CODE_EPOCH_MASK {
        return None;
    }
    if is_setter && is_global(vm, id) {
        let (key, payload) = probe_entry(vm, start, atom, false)?;
        let ProtoPayload::Accessor(found) = payload else {
            return None;
        };
            found.setter
            found.getter
            || found.getter.to_bits() == found.setter.to_bits()
            | if key.above { ACCESSOR_ABOVE } else { 0 };
        (start, key.epoch, flags)
        super::accessors::bind_trivial(vm, target)
    let getters =
        table::<AccessorEntry, GETTERS>(&mut vm.proto_cache.getters, AccessorEntry::EMPTY);
        getters[slot ^ 1] = AccessorEntry::EMPTY;
    getters[slot] = AccessorEntry::new(
        subj,
        epoch,
        vm.chunks.evictions(),
        flags,
        tag,
        data,
        FastTarget::Js(target),
    );
/// Records a stateless native getter for `(proto, atom)` beside the JS accessor entries.
pub(crate) fn record_native_accessor(
    vm: &mut Vm,
    proto: ObjectId,
    callee: ObjectId,
    magic: u16,
    above: bool,
    let flags = if above { ACCESSOR_ABOVE } else { 0 };
    let subj = subject(proto.raw(), atom);
    let pair_base = choose_getter_pair(vm, getter_set(proto.raw(), atom), subj);
    let getters =
        table::<AccessorEntry, GETTERS>(&mut vm.proto_cache.getters, AccessorEntry::EMPTY);
    if getters[pair_base ^ 1].subject != subj {
        getters[pair_base ^ 1] = AccessorEntry::EMPTY;
    }
    getters[pair_base] = AccessorEntry::new(
        subj,
        entry_epoch,
        vm.chunks.evictions(),
        flags,
        super::accessors::TRIVIAL_NONE,
        0,
        FastTarget::Native(NativeAccessor { callee, magic }),
    );
}
/// The native accessor cached for `(proto, atom)`, when it is still the property's getter.
#[inline(always)]
pub(crate) fn probe_native_accessor(
    vm: &Vm,
    proto: ObjectId,
    atom: Atom,
) -> Option<NativeAccessor> {
    let (callee, _) = probe_getter_entry(vm, proto, atom)?;
    let callee = callee.as_object()?;
    let getters = vm.proto_cache.getters.as_deref()?;
    let set = getter_set(proto.raw(), atom);
    let subj = subject(proto.raw(), atom);
    let code_epoch = vm.chunks.evictions();
    for base in [set, set + 2] {
        let entry = &getters[base];
        let Some(FastTarget::Native(native)) = entry.target else {
            continue;
        };
        if entry.subject != subj
            || entry.flags() & (ACCESSOR_OWN | ACCESSOR_SETTER | ACCESSOR_SHAPE) != 0
            || entry.code_epoch() != code_epoch
            || entry.epoch != epoch(vm, proto, entry.flags() & ACCESSOR_ABOVE != 0)
        {
            continue;
        }
        return (native.callee == callee).then_some(native);
    }
    None
}
/// Inserts one way of the 2-way prototype set, keeping the answer and the typed-length marker
/// for one `(start, atom)` in separate ways.
fn insert_proto(entries: &mut [ProtoEntry; PROTO_ENTRIES], key: Key, value: ProtoPayload) {
    let index = set_base(
        (key.subject >> 32) as u32,
        Atom(key.subject as u32),
        PROTO_ENTRIES - 1,
    );
    let prev = entries[index].key;
    let same = prev.subject == key.subject && prev.typed == key.typed;
    if prev.subject != 0 && !same {
    entries[index] = ProtoEntry { key, value };
fn payload_value(payload: ProtoPayload) -> Value {
    match payload {
        ProtoPayload::Data(value) => value,
        ProtoPayload::Missing => Value::UNDEFINED,
        ProtoPayload::Accessor(_) | ProtoPayload::TypedLength => Value::EMPTY,
    }
}
#[inline(always)]
    match probe_entry(vm, start, atom, false) {
        Some((_, payload)) => payload_value(payload),
/// Checks whether `atom` exists on `start`'s prototype chain using the prototype set.
    if let Some((key, _)) = probe_entry(vm, start, atom, false) {
        return Some(!key.missing);
    probe_entry(vm, start, atom, false).map(|(key, _)| !key.missing)
    if let Some((_, payload)) = probe_entry(vm, start, atom, false) {
        match payload {
            ProtoPayload::Data(value) if !value.is_empty() => return Some(Found::Data(value)),
            ProtoPayload::Missing => return Some(Found::Data(Value::UNDEFINED)),
            ProtoPayload::Accessor(accessor) => return Some(Found::Accessor(accessor)),
            _ => {}
        }
        typed: false,
    let payload = match found {
        Found::Data(value) => ProtoPayload::Data(value),
        Found::Accessor(value) => ProtoPayload::Accessor(value),
    };
    let entries = table::<ProtoEntry, PROTO_ENTRIES>(&mut vm.proto_cache.proto, ProtoEntry::EMPTY);
    insert_proto(entries, key, payload);
    if is_kind_computed_atom(vm, atom) {
        if computes_properties(header) || is_global(vm, id) {
    let key = Key {
        subject: subject(proto.raw(), Atom::LENGTH),
        above: true,
        missing: false,
        typed: true,
    };
    let entries = table::<ProtoEntry, PROTO_ENTRIES>(&mut vm.proto_cache.proto, ProtoEntry::EMPTY);
    insert_proto(entries, key, ProtoPayload::TypedLength);
    probe_entry(vm, proto, Atom::LENGTH, true)
        .is_some_and(|(_, payload)| matches!(payload, ProtoPayload::TypedLength))
        current = if Some(id) == owner {
            None
        } else {
            header.proto
        };
        return if creates_on_first_use(vm, header, atom) {
    answer(find_by_name(vm, cells, id, atom))
    if computes_properties(header) || creates_on_first_use(vm, header, atom) {
    let known = probe_entry(vm, start, atom, false).and_then(|(_, payload)| match payload {
        ProtoPayload::Accessor(accessor) => Some(accessor),
        _ => None,
    });
        && !is_kind_computed_atom(vm, atom)
        && !is_global(vm, start)
/// Dictionaries all have the same shape, and a full site has no room for another one. In both
/// cases the shape decides nothing, so the receiver itself is searched before its prototypes.
#[inline(never)]
pub(crate) fn find_by_name(vm: &mut Vm, cells: *mut u64, id: ObjectId, atom: Atom) -> Value {
    let word0 = super::header_word(cells, id, 0);
    let word3 = super::header_word(cells, id, 3);
    let shape = ShapeId(word0 as u32);
    let kind_raw = (word3 >> 16) & 0xFF;
    if kind_raw == ObjectKind::Host as u64
        || kind_raw == ObjectKind::Proxy as u64
        || shape == ShapeId::PROXY
        || (shape == ShapeId::DICT && !dict_cache_allows(kind_raw as u8))
    {
        return Value::EMPTY;
    }
    if shape.is_dynamic() && atom != vm.atom_prototype {
        if let Some(slot) = place_inline(vm, shape, atom) {
            if slot.flags.is_accessor() {
                return Value::EMPTY;
            }
            let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
            return super::own_value(vm, cells, id, word3, u32::from(slot.offset));
        }
        if kind_raw != ObjectKind::Ordinary as u64
            && creates_on_first_use(vm, vm.heap.header(id), atom)
        {
            return Value::EMPTY;
        }
        let found = match ObjectId::from_raw((word0 >> 32) as u32) {
            Some(start) => probe_or_search(vm, start, atom),
            None => Value::EMPTY,
        };
        if found.is_empty() {
            vm.proto_cache.last_absent = subject(shape.0, atom);
        }
        return found;
    }
    if shape == ShapeId::EMPTY {
        if kind_raw != ObjectKind::Ordinary as u64
            && creates_on_first_use(vm, vm.heap.header(id), atom)
        {
            return Value::EMPTY;
        }
        return match ObjectId::from_raw((word0 >> 32) as u32) {
            Some(start) => probe_or_search(vm, start, atom),
            None => Value::EMPTY,
        };
    }
    find_by_name_slow(vm, id, atom)
}

#[cold]
#[inline(never)]
fn find_by_name_slow(vm: &mut Vm, id: ObjectId, atom: Atom) -> Value {
    let header = vm.heap.header(id);
    let missing = match own_property(vm, id, header, atom) {
        Own::Found(Found::Data(value)) => return value,
        Own::Found(Found::Accessor(_)) | Own::Other => false,
        Own::Missing => true,
    };
    match header.proto {
        Some(start) if missing => probe_or_search(vm, start, atom),
        _ => Value::EMPTY,
    }
}
