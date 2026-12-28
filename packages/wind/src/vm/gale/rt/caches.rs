// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property, element and global access behind the caches of compiled code.
use super::*;
use crate::builtins::collections::keyed;
use crate::builtins::regexp_cache::alloc_regexp;
use crate::parser::RegExpFlags;
use crate::shape::PropSlot;
use std::sync::Arc;

/// What a site compares its receiver with. A dictionary's shape says nothing, so such a site is
/// for this one object.
fn word_of(vm: &Vm, id: ObjectId) -> u64 {
    if vm.heap.shape_of(id) == ShapeId::DICT {
        u64::from(id.raw())
    } else {
        vm.heap.get_word(id.raw(), 0)
    }
}
/// What a site expects: 0, or one more than a compiled function, or a native with the top bit set.
fn expected(n: u32) -> Expect {
    match n {
        0 => Expect::Any,
        n if n >> 31 != 0 => Expect::Native(n & 0x7FFF_FFFF),
        n => Expect::Fn(n - 1),
    }
}
/// The most places a site can have as a line; more are a direct-mapped table.
const LINEAR_WAYS: u32 = 4;
/// Multiplier that spreads prototype numbers spaced by slab sizes over the table.
const SPREAD_MUL: u32 = 0xEC3E_433B;
/// Picks the direct-mapped place of `word` among `slots` places.
#[inline]
fn spread_place(word: u64, slots: u32) -> u32 {
    let high = ((word >> 32) as u32).wrapping_mul(SPREAD_MUL) >> 28;
    (high ^ word as u32) & (slots - 1)
}
/// Remembers `word` and `value` at `at`, in a line or in a direct-mapped table.
#[inline]
fn store_place(at: u32, slots: u32, word: u64, value: u64) {
    if slots <= LINEAR_WAYS {
        fill_place(at, slots, word, value);
        return;
    }
    let place = at + 8 + 16 * spread_place(word, slots);
    unsafe {
        if peek64(place) == NO_WAY {
            rt().filled.push(place);
            super::super::RELIES.store(true, core::sync::atomic::Ordering::Relaxed);
        }
        poke64(place, word);
        poke64(place + 8, value);
    }
}
/// An own property of `id` with header `h`, when its shape stores it plainly.
#[inline]
fn own_at(
    vm: &Vm,
    id: ObjectId,
    h: crate::heap::ObjHeader,
    atom: Atom,
) -> Option<(crate::shape::PropertyFlags, Value)> {
    let slot = vm.heap.shapes.lookup(h.shape, atom)?;
    Some((slot.flags, vm::read_own_slot(vm, id, h, slot.offset)))
}
/// The value of an inherited plain data property, or `None` for the engine to answer. Marks the
/// prototypes the way `on_chain` does, without building its list.
#[inline]
fn fast_inherited(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    const MAX_CHAIN: usize = 8;
    if crate::vm::prop_policy::is_kind_computed_atom(vm, atom) {
        return None;
    }
    let first = vm.heap.header(id);
    if first.shape == ShapeId::DICT
        || crate::vm::prop_policy::creates_on_first_use(vm, first, atom)
        || vm.global_object == Some(id)
        || vm::answers_itself(vm, id, first, atom)
        || own_at(vm, id, first, atom).is_some()
    {
        return None;
    }
    let mut chain: [Option<ObjectId>; MAX_CHAIN] = [None; MAX_CHAIN];
    let mut len = 0usize;
    let mut at = first.proto;
    let value = loop {
        let Some(o) = at else {
            break Value::UNDEFINED;
        };
        let h = vm.heap.header(o);
        if h.shape == ShapeId::DICT
            || vm.global_object == Some(o)
            || crate::vm::prop_policy::creates_on_first_use(vm, h, atom)
            || vm::answers_itself(vm, o, h, atom)
        {
            return None;
        }
        *chain.get_mut(len)? = Some(o);
        len += 1;
        if let Some((flags, value)) = own_at(vm, o, h, atom) {
            if flags.is_accessor() || value.is_empty() {
                return None;
            }
            break value;
        }
        at = h.proto;
    };
    for o in chain.into_iter().flatten() {
        let mut h = vm.heap.header(o);
        if h.flags & crate::heap::FLAG_IS_PROTO == 0 {
            h.flags |= crate::heap::FLAG_IS_PROTO;
            vm.heap.set_header(o, &h);
        }
    }
    Some(value)
}
/// The value of a property that the receiver does not own, or `SENTINEL`. Remembers it in one of
/// `n` places, as `[shape and prototype, value]`.
#[unsafe(no_mangle)]
pub extern "C" fn h_fill_get(at: u32, n: u32, id: u32, name: u32, expect: u32) -> u64 {
    let vm = vm();
    rt().helper_calls[3] += 1;
    let Some(id) = ObjectId::from_raw(id) else {
        return SENTINEL;
    };
    let slots = n & 255;
    let only_lasting = n & ONLY_LASTING != 0;
    let expect = expected(expect);
    let fits = |vm: &mut Vm, v: Value| expect == Expect::Any || vm.gale_expected(v, expect);
    let atom = atom_of(name);
    let word = vm.heap.get_word(id.raw(), 0);
    let dict = word as u32 == ShapeId::DICT.0;
    if !dict && let Some(value) = fast_inherited(vm, id, atom) {
        if !fits(vm, value) {
            return SENTINEL;
        }
        store_place(at, slots, word, value.to_bits());
        return value.to_bits();
    }
    // Caching what one dictionary holds makes every write to it expensive, so only functions are
    // worth it: modules, `Math`.
    let own = if dict {
        vm::peek_own(vm, id, atom)
    } else {
        None
    };
    // What a function of the page only inherits, like `call`, is not: the page may keep a variable
    // in a property of that function.
    let lasting = !dict
        || vm.intrinsics.object_proto == Some(id)
        || vm.intrinsics.array_proto == Some(id)
        || vm.intrinsics.regexp_proto == Some(id)
        || vm.heap.kind_of(id) == ObjectKind::NativeFn
        || own.is_some_and(|v| matches!(target_of(vm, v), Target::Fn(_) | Target::Native(_)));
    let value = match lasting
        .then(|| vm::inherited_or_absent(vm, id, atom))
        .flatten()
    {
        Some(v) => v,
        None if only_lasting => return SENTINEL,
        None => {
            // Not something to rely on next time, but it can still be the answer for now.
            let now = own.or_else(|| {
                if dict {
                    let v = Value::from_bits(inherited_by_dict(vm, id, atom));
                    return Some(v).filter(|v| v.to_bits() != SENTINEL);
                }
                let v = Value::from_object(id);
                (!vm::needs_engine(vm, v, atom, false))
                    .then(|| vm::peek_property(vm, v, atom).unwrap_or(Value::UNDEFINED))
            });
            return match now.filter(|v| !v.is_empty()) {
                Some(v) if fits(vm, v) => v.to_bits(),
                _ => SENTINEL,
            };
        }
    };
    if !fits(vm, value) {
        return SENTINEL;
    }
    store_place(at, slots, word_of(vm, id), value.to_bits());
    value.to_bits()
}
/// A named read of a dictionary that its site's position did not answer. Remembers the position for
/// next time. With `getter`, the answer is the getter of an own accessor instead of a value.
#[unsafe(no_mangle)]
pub extern "C" fn h_dict_get(cell: u32, obj: u64, name: u32, getter: u32) -> u64 {
    let vm = vm();
    rt().helper_calls[18] += 1;
    let Some(id) = Value::from_bits(obj).as_object() else {
        return SENTINEL;
    };
    let atom = atom_of(name);
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT
        && !matches!(
            header.kind,
            ObjectKind::Host | ObjectKind::Proxy | ObjectKind::TypedArray
        )
        && let Some(dict) = vm.heap.dicts.get_raw(header.aux)
        && let Some(e) = dict.get(atom)
        && let Some(at) = dict.position(atom)
    {
        if e.flags.is_accessor() != (getter != 0) || e.value.is_empty() {
            return SENTINEL;
        }
        unsafe {
            poke32(cell, at as u32);
            poke32(cell + 4, atom.0.wrapping_add(1)); // Zero means that nothing was found yet.
        }
        return e.value.to_bits();
    }
    if getter != 0 {
        SENTINEL
    } else {
        h_get_any(obj, name)
    }
}
/// The same for the getter of a property.
#[unsafe(no_mangle)]
pub extern "C" fn h_fill_getter(at: u32, n: u32, id: u32, name: u32, expect: u32) -> u64 {
    let vm = vm();
    rt().helper_calls[3] += 1;
    let Some(id) = ObjectId::from_raw(id) else {
        return SENTINEL;
    };
    let slots = n & 255;
    let atom = atom_of(name);
    let Some(getter) = vm::getter_of(vm, id, atom) else {
        return SENTINEL;
    };
    if !vm.gale_expected(getter, expected(expect)) {
        return SENTINEL;
    }
    let shape = vm.heap.shape_of(id);
    if shape == ShapeId::DICT {
        vm::watch_chain(vm, id);
        store_place(at, slots, word_of(vm, id), getter.to_bits());
    } else if !vm::has_own_plain(vm, id, atom) {
        // Only inherited accessors share one getter closure across every object of a shape.
        if let Some(proto) = vm.heap.proto_of(id) {
            vm::watch_chain(vm, proto);
        }
        store_place(at, slots, word_of(vm, id), getter.to_bits());
    }
    getter.to_bits()
}
/// The same for the setter of a property.
#[unsafe(no_mangle)]
pub extern "C" fn h_fill_setter(at: u32, n: u32, id: u32, name: u32, expect: u32) -> u64 {
    let vm = vm();
    rt().helper_calls[3] += 1;
    let Some(id) = ObjectId::from_raw(id) else {
        return SENTINEL;
    };
    let slots = n & 255;
    let atom = atom_of(name);
    let Some(setter) = vm::setter_of(vm, id, atom) else {
        return SENTINEL;
    };
    if !vm.gale_expected(setter, expected(expect)) {
        return SENTINEL;
    }
    let shape = vm.heap.shape_of(id);
    if shape == ShapeId::DICT {
        vm::watch_chain(vm, id);
        store_place(at, slots, word_of(vm, id), setter.to_bits());
    } else if !vm::has_own_plain(vm, id, atom) {
        if let Some(proto) = vm.heap.proto_of(id) {
            vm::watch_chain(vm, proto);
        }
        store_place(at, slots, word_of(vm, id), setter.to_bits());
    }
    setter.to_bits()
}
/// Reads a property that is an accessor, or anything else that can run code. The caller's frames
/// are in place.
#[unsafe(no_mangle)]
pub extern "C" fn h_read(obj: u64, name: u32) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    rt().helper_calls[15] += 1;
    let obj = Value::from_bits(obj);
    let atom = atom_of(name);
    if let Some(id) = obj.as_object()
        && let Some(proto) = vm.heap.proto_of(id)
        && !matches!(vm.heap.kind_of(id), ObjectKind::Host | ObjectKind::Proxy)
        && !vm::answers_itself(vm, id, vm.heap.header(id), atom)
        && !vm::has_own_plain(vm, id, atom)
    {
        let epoch = vm.heap.shapes.global_proto_epoch();
        let at = ((proto.raw() ^ atom.0.wrapping_mul(0x9E37)) & 255) as usize;
        let e = rt().getters[at];
        let getter = if (e.0, e.1, e.2) == (proto.raw(), atom.0, epoch) {
            Some(e.3)
        } else {
            let found = vm::getter_of(vm, proto, atom).filter(|g| {
                g.as_object()
                    .is_some_and(|g| vm.heap.kind_of(g) == ObjectKind::NativeFn)
            });
            if let Some(g) = found {
                vm::watch_chain(vm, proto);
                rt().getters[at] = (proto.raw(), atom.0, vm.heap.shapes.global_proto_epoch(), g);
            }
            found
        };
        if let Some(getter) = getter.and_then(Value::as_object)
            && let Some(native) = vm
                .natives
                .get(vm.heap.header(getter).aux_u32 as usize)
                .copied()
        {
            return native_result(native.call(vm, host, getter, obj, &[]));
        }
    }
    native_result(vm::get_property(vm, host, obj, atom))
}
/// Reads a named property that objects of many shapes have, or do not have. `SENTINEL` when page
/// code would run.
#[unsafe(no_mangle)]
pub extern "C" fn h_get_any(obj: u64, name: u32) -> u64 {
    let vm = vm();
    rt().helper_calls[16] += 1;
    let Some(id) = Value::from_bits(obj).as_object() else {
        return SENTINEL;
    };
    let atom = atom_of(name);
    if atom == Atom::LENGTH {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Array && header.shape != ShapeId::DICT {
            let len = header.elements.map_or(0, |e| vm.heap.elements.len(e));
            return Value::from_u32(len).to_bits();
        }
        if header.kind == ObjectKind::TypedArray
            && header.shape != ShapeId::DICT
            && crate::vm::property::is_integer_indexed(vm, id)
            && vm.heap.shapes.lookup(header.shape, atom).is_none()
            && let Some(view) = vm.heap.typed_arrays.get_raw(header.payload as u32)
        {
            return Value::from_u32(view.length).to_bits();
        }
    }
    let word = vm.heap.get_word(id.raw(), 0);
    // Classes with the same properties differ only in the prototype, the upper half.
    let mixed = word ^ (word >> 21) ^ (word >> 32);
    let slot = ((mixed ^ u64::from(name).wrapping_mul(0x9E37)) & 1023) as usize;
    let epoch = vm.heap.shapes.global_proto_epoch();
    let e = any_cache()[slot];
    if e.word == word && e.name == name {
        if e.slot != u32::MAX {
            return vm::read_own_slot(vm, id, vm.heap.header(id), e.slot as u16).to_bits();
        }
        if e.epoch == epoch {
            return e.value;
        }
    }
    let shape = vm.heap.shape_of(id);
    if shape != ShapeId::DICT
        && let Some(s) = vm.heap.shapes.lookup(shape, atom)
    {
        if s.flags.is_accessor() {
            return SENTINEL;
        }
        any_cache()[slot] = AnyEntry {
            word,
            name,
            slot: u32::from(s.offset),
            epoch: 0,
            value: 0,
        };
        return vm::read_own_slot(vm, id, vm.heap.header(id), s.offset).to_bits();
    }
    if shape != ShapeId::DICT
        && let Some(v) = vm::inherited_or_absent(vm, id, atom)
    {
        let epoch = vm.heap.shapes.global_proto_epoch();
        any_cache()[slot] = AnyEntry {
            word,
            name,
            slot: u32::MAX,
            epoch,
            value: v.to_bits(),
        };
        return v.to_bits();
    }
    let own = vm
        .heap
        .dicts
        .get_raw(vm.heap.header(id).aux)
        .filter(|_| shape == ShapeId::DICT)
        .map(|d| d.get(atom).map(|e| (e.flags.is_accessor(), e.value)));
    match own {
        // Not a dictionary, or one whose properties are not only in there.
        None => {}
        Some(Some((accessor, value))) => {
            return if accessor || value.is_empty() {
                SENTINEL
            } else {
                value.to_bits()
            };
        }
        Some(None) => return inherited_by_dict(vm, id, atom),
    }
    vm::peek_own(vm, id, atom)
        .or_else(|| vm::peek_plain(vm, id, atom))
        .filter(|v| !v.is_empty())
        .map_or(SENTINEL, Value::to_bits)
}
/// A property that a dictionary does not have itself, remembered for each prototype.
fn inherited_by_dict(vm: &mut Vm, id: ObjectId, atom: Atom) -> u64 {
    let header = vm.heap.header(id);
    let kind = u64::from(header.kind.as_u8()) << 40;
    // No header has the top bit, so this is no receiver's shape.
    let word = 1 << 63 | kind | header.proto.map_or(0, |p| u64::from(p.raw()));
    let slot = ((word ^ word >> 40 ^ u64::from(atom.0).wrapping_mul(0x9E37)) & 1023) as usize;
    let e = any_cache()[slot];
    if e.word == word
        && e.name == atom.0
        && e.slot == u32::MAX
        && e.epoch == vm.heap.shapes.global_proto_epoch()
    {
        return e.value;
    }
    let Some(v) = vm::inherited_by_dict(vm, id, atom) else {
        return vm::peek_plain(vm, id, atom)
            .filter(|v| !v.is_empty())
            .map_or(SENTINEL, Value::to_bits);
    };
    let epoch = vm.heap.shapes.global_proto_epoch();
    any_cache()[slot] = AnyEntry {
        word,
        name: atom.0,
        slot: u32::MAX,
        epoch,
        value: v.to_bits(),
    };
    v.to_bits()
}
/// Whether nothing on the prototypes is in the way of a new property, like a setter. Remembers the
/// prototype in one of `n` places, and in a table for sites that see more.
#[unsafe(no_mangle)]
pub extern "C" fn h_fill_add(at: u32, n: u32, id: u32, name: u32) -> i32 {
    let vm = vm();
    rt().helper_calls[4] += 1;
    let Some(id) = ObjectId::from_raw(id) else {
        return 0;
    };
    let atom = atom_of(name);
    let proto = vm.heap.proto_of(id).map_or(0, ObjectId::raw);
    let known = (proto, atom.0, vm.heap.shapes.global_proto_epoch());
    let slot = ((proto ^ atom.0.wrapping_mul(0x9E37)) & 1023) as usize;
    if rt().adds[slot] != known {
        if !vm::plain_add(vm, id, atom) {
            return 0;
        }
        rt().adds[slot] = (known.0, known.1, vm.heap.shapes.global_proto_epoch());
    }
    // The table is fast enough for the prototypes that find no place.
    if free_place(at, n).is_some() {
        fill_place(at, n, proto.into(), 0);
    }
    1
}
/// The value of a top-level variable, by its number in the link data. Afterwards compiled code
/// finds it itself: a copy, or the place of the binding for one that changes. `SENTINEL` when the
/// name has to be looked up each time.
#[unsafe(no_mangle)]
pub extern "C" fn h_global(index: u32) -> u64 {
    const COPIES: u32 = 4;
    let vm = vm();
    rt().helper_calls[5] += 1;
    let (name, at, changes) = rt().meta.globals[index as usize];
    let Some(slot) = vm.slot_to_hold(atom_of(name)) else {
        return SENTINEL;
    };
    let value = vm.global_at(slot).to_bits();
    if changes {
        vm.keep_global(slot);
        unsafe { poke32(at, u32::from(slot) * size_of::<GlobalBinding>() as u32) };
        return value;
    }
    // Watching makes writes slower, so a variable that changes after all is left alone.
    let copies = unsafe { peek32(at + 4) };
    if copies < COPIES {
        vm.watch_global(slot);
        rt().copies.insert(slot, at);
        unsafe {
            poke32(at + 4, copies + 1);
            poke64(at + GLOBAL_VALUE, value);
            poke32(at, 1);
        }
    }
    value
}
/// Fills a construct site: `[shape and prototype of the constructor, its id, offset of its slot for
/// "prototype", that slot's value]`. The value's low half is the prototype of instances. A site
/// compares all of that, so writes to other properties of a constructor cost nothing: Vue sets
/// `Dep.target` around every evaluation of a watcher.
#[unsafe(no_mangle)]
pub extern "C" fn h_fill_ctor(cell: u32, closure: u32) -> i32 {
    let vm = vm();
    rt().helper_calls[6] += 1;
    let Some(id) = ObjectId::from_raw(closure) else {
        return 0;
    };
    let Some(own) = vm::fast_prototype(vm, id, vm.atom_prototype) else {
        return 0;
    };
    let Some(proto) = own.or(vm.intrinsics.object_proto) else {
        return 0;
    };
    let header = vm.heap.header(id);
    // A dictionary's shape says nothing about its slots, so such a site asks again each time.
    // Bit 0 of the cached offset marks an overflow slot (`(8 * over_idx) | 1`); inline slots are
    // 8-byte aligned byte offsets from the cell header (`32 + 8 * inline_idx`).
    let slot = vm
        .heap
        .shapes
        .lookup(header.shape, vm.atom_prototype)
        .filter(|_| own.is_some())
        .filter(|_| !matches!(header.shape, ShapeId::DICT | ShapeId::PROXY));
    let offset = slot.map_or(0, |s| {
        if s.offset < u16::from(header.inline_cap) {
            32 + 8 * u32::from(s.offset)
        } else {
            (8 * (u32::from(s.offset) - u32::from(header.inline_cap))) | 1
        }
    });
    unsafe {
        poke64(cell, slot.map_or(0, |_| vm.heap.get_word(id.raw(), 0)));
        poke32(cell + 8, closure);
        poke32(cell + 12, offset);
        poke64(cell + 16, Value::from_object(proto).to_bits());
    }
    1
}
/// The method of strings with this name, or `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_fill_str(at: u32, name: u32) -> u64 {
    let vm = vm();
    let Some(value) = vm::string_method(vm, atom_of(name)) else {
        return SENTINEL;
    };
    fill_place(at, 1, 0, value.to_bits());
    value.to_bits()
}
/// `lhs instanceof rhs` when that runs nothing of the page, else -1.
#[unsafe(no_mangle)]
pub extern "C" fn h_instanceof(lhs: u64, rhs: u64) -> i32 {
    match crate::vm::instance_of::instance_of_function(
        vm(),
        Value::from_bits(lhs),
        Value::from_bits(rhs),
    ) {
        Some(yes) => i32::from(yes),
        None => -1,
    }
}
/// Whether `id` is a plain array whose iteration runs no page code.
fn open_plain_array(vm: &mut Vm, id: ObjectId) -> bool {
    vm.heap.kind_of(id) == ObjectKind::Array
        && crate::builtins::collections::array_fast_path_ok(vm, id)
}
/// Whether `value` is a plain `Map` or `Set` whose iteration runs no page code.
fn open_plain_collection(vm: &mut Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    match vm.heap.kind_of(id) {
        ObjectKind::Set => crate::vm::iter::is_plain_set(vm, id),
        ObjectKind::Map => crate::vm::iter::is_plain_map(vm, id),
        _ => false,
    }
}
/// Whether `source` is a plain array or intact string that can use a register position.
#[unsafe(no_mangle)]
pub extern "C" fn h_iter_open_arr(source: u64) -> i32 {
    let vm = vm();
    let value = Value::from_bits(source);
    if value.is_undefined() {
        let ok = crate::vm::arrays_are_intact(vm);
        if ok {
            *super::array_iter_epoch() = vm.heap.shapes.global_proto_epoch();
        }
        return i32::from(ok);
    }
    if value.is_string() {
        return i32::from(crate::vm::iter::string_is_intact(vm));
    }
    let Some(id) = value.as_object() else {
        return 0;
    };
    let ok = open_plain_array(vm, id);
    if ok && crate::vm::arrays_are_intact(vm) {
        *super::array_iter_epoch() = vm.heap.shapes.global_proto_epoch();
    }
    i32::from(ok)
}
/// Whether `iter` is a position cursor whose target needs no `return` call on early exit.
#[unsafe(no_mangle)]
pub extern "C" fn h_iter_skip_close(iter: u64, target: u64) -> i32 {
    let vm = vm();
    let raw = Value::from_bits(iter);
    if !raw.as_i32().is_some_and(|pos| pos >= 0) {
        return 0;
    }
    if Value::from_bits(target).is_string() {
        i32::from(crate::vm::iter::string_is_intact(vm))
    } else {
        if crate::vm::arrays_are_intact(vm) {
            *super::array_iter_epoch() = vm.heap.shapes.global_proto_epoch();
            return 1;
        }
        0
    }
}
/// A hidden engine binding by name, when it is an object.
fn hidden_global_object(vm: &Vm, name: &[u8]) -> Option<ObjectId> {
    let atom = vm.atoms.find_bytes(name)?;
    vm.global_binding(atom)?.value.as_object()
}
/// The built-in iterator method of `obj`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_get_sym_fast(obj: u64, sym: u64) -> u64 {
    let vm = vm();
    let Some(symbol) = Value::from_bits(sym).as_symbol() else {
        return SENTINEL;
    };
    if symbol != crate::builtins::symbol::SYMBOL_ITERATOR {
        return SENTINEL;
    }
    let value = Value::from_bits(obj);
    if let Some(id) = value.as_object()
        && open_plain_array(vm, id)
    {
        return vm
            .intrinsics
            .array_values
            .map_or(SENTINEL, |m| Value::from_object(m).to_bits());
    }
    __slow_h_get_sym_fast(obj)
}
/// Map, Set and String `@@iterator` lookup, kept out of the hot path.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_get_sym_fast(obj: u64) -> u64 {
    let vm = vm();
    let value = Value::from_bits(obj);
    let method = if let Some(id) = value.as_object() {
        if open_plain_array(vm, id) {
            vm.intrinsics.array_values
        } else if open_plain_collection(vm, value) {
            match vm.heap.kind_of(id) {
                ObjectKind::Map => vm.intrinsics.map_entries,
                ObjectKind::Set => vm.intrinsics.set_values,
                _ => None,
            }
        } else {
            None
        }
    } else if value.is_string() && crate::vm::iter::string_is_intact(vm) {
        hidden_global_object(vm, b"__ks_string_iter_fn")
    } else {
        None
    };
    method.map_or(SENTINEL, |id| Value::from_object(id).to_bits())
}
/// One code point read from flat string text: its scalar value and code unit width.
enum FlatChar {
    One(u32),
    Pair(u32),
    Exhausted,
    Rope,
}
#[inline]
fn flat_char_step(strings: &crate::string::StringArena, id: StringId, index: u32) -> FlatChar {
    match strings.text(id) {
        Some(crate::string::Text::Latin1(bytes)) => match bytes.get(index as usize) {
            Some(&byte) => FlatChar::One(u32::from(byte)),
            None => FlatChar::Exhausted,
        },
        Some(crate::string::Text::Utf16(units)) => utf16_char_step(
            units.get(index as usize).copied(),
            units.get(index as usize + 1).copied(),
        ),
        Some(crate::string::Text::Wide(wide)) => {
            utf16_char_step(wide.unit_at(index), wide.unit_at(index + 1))
        }
        None => FlatChar::Rope,
    }
}
/// One code point from a UTF-16 unit and the unit after it.
#[inline]
fn utf16_char_step(first: Option<u16>, second: Option<u16>) -> FlatChar {
    let Some(first) = first else {
        return FlatChar::Exhausted;
    };
    if matches!(first, 0xD800..=0xDBFF)
        && let Some(second) = second
        && matches!(second, 0xDC00..=0xDFFF)
    {
        let code = 0x1_0000 + ((u32::from(first) - 0xD800) << 10) + (u32::from(second) - 0xDC00);
        return FlatChar::Pair(code);
    }
    FlatChar::One(u32::from(first))
}
#[derive(Clone, Copy)]
struct CharCacheEntry {
    code: u32,
    id: u32,
}
const CHAR_CACHE_LEN: usize = 128;
const NO_CHAR: CharCacheEntry = CharCacheEntry {
    code: u32::MAX,
    id: 0,
};
static mut CHAR_CACHE: [CharCacheEntry; CHAR_CACHE_LEN] = [NO_CHAR; CHAR_CACHE_LEN];
#[inline(always)]
#[allow(static_mut_refs)]
fn char_cache() -> &'static mut [CharCacheEntry; CHAR_CACHE_LEN] {
    unsafe { &mut CHAR_CACHE }
}
#[inline]
fn char_cache_slot(code: u32) -> usize {
    ((code.wrapping_mul(0x9E37_79B1) >> 20) & (CHAR_CACHE_LEN as u32 - 1)) as usize
}
fn text_is_code(text: crate::string::Text<'_>, code: u32) -> bool {
    match text {
        crate::string::Text::Latin1(bytes) => {
            code <= 0xFF && bytes.len() == 1 && bytes[0] == code as u8
        }
        crate::string::Text::Utf16(units) => units_are_code(units, code),
        crate::string::Text::Wide(wide) => {
            let units = wide.to_vec();
            units_are_code(&units, code)
        }
    }
}
/// Whether UTF-16 `units` spell exactly the single code point `code`.
fn units_are_code(units: &[u16], code: u32) -> bool {
    if code >= 0x1_0000 {
        let low = code - 0x1_0000;
        let lead = 0xD800 + (low >> 10) as u16;
        let trail = 0xDC00 + (low & 0x3FF) as u16;
        units.len() == 2 && units[0] == lead && units[1] == trail
    } else {
        units.len() == 1 && u32::from(units[0]) == code
    }
}
/// Returns the string of a non-ASCII code point, reusing equal code points when still live.
fn char_piece(vm: &mut Vm, code: u32) -> StringId {
    let at = char_cache_slot(code);
    let entry = char_cache()[at];
    if entry.code == code {
        let id = StringId(entry.id);
        let hit = vm
            .heap
            .strings
            .text(id)
            .is_some_and(|text| text_is_code(text, code));
        if hit {
            return id;
        }
    }
    let rests = vm.heap.rests(true);
    let piece = if code >= 0x1_0000 {
        let low = code - 0x1_0000;
        let units = [0xD800 + (low >> 10) as u16, 0xDC00 + (low & 0x3FF) as u16];
        vm.heap.strings.intern_utf16(&units)
    } else {
        vm.heap.strings.intern_utf16(&[code as u16])
    };
    vm.heap.rests(rests);
    char_cache()[at] = CharCacheEntry { code, id: piece.0 };
    piece
}
/// Advances a string `for..of` cursor by one code point, returning `(next_pos << 32) | sid`
/// or `u64::MAX` when exhausted.
#[unsafe(no_mangle)]
pub extern "C" fn h_iter_step_str(source: u64, pos: i32) -> u64 {
    let Some(str_id) = Value::from_bits(source).as_string() else {
        return u64::MAX;
    };
    let vm = vm();
    let index = pos as u32;
    if !str_id.is_gc_managed() {
        if str_id.0 == 0 || index != 0 {
            return u64::MAX;
        }
        return (1u64 << 32) | u64::from(str_id.0);
    }
    let (code, width) = match flat_char_step(&vm.heap.strings, str_id, index) {
        FlatChar::One(code) => (code, 1u32),
        FlatChar::Pair(code) => (code, 2),
        FlatChar::Exhausted => return u64::MAX,
        FlatChar::Rope => {
            let rests = vm.heap.rests(true);
            let step = vm.heap.strings.next_code_point(str_id, index);
            vm.heap.rests(rests);
            return match step {
                Some((piece, next)) => (u64::from(next) << 32) | u64::from(piece.0),
                None => u64::MAX,
            };
        }
    };
    let piece = if code < 128 {
        StringId(code + 1)
    } else {
        char_piece(vm, code)
    };
    let next = index + width;
    (u64::from(next) << 32) | u64::from(piece.0)
}
/// Decodes a private key upvalue (`i32`) into its private `Atom`, matching `private_ops::key_atom`.
fn private_key_atom(key: Value) -> Option<Atom> {
    let number = key.as_i32().and_then(|n| u32::try_from(n).ok())?;
    if number >= crate::vm::call_cold::PRIVATE_KEY_BIT {
        return None;
    }
    let name =
        crate::vm::call_cold::PRIVATE_SYMBOL_BIT | crate::vm::call_cold::PRIVATE_KEY_BIT | number;
    Some(Atom::from_symbol(crate::value::SymbolId(name)))
}
/// Returns the slot for `closure`, `upval` and `shape`.
#[inline]
fn private_cache_place(closure: u32, upval: u32, shape: u32) -> usize {
    ((closure.wrapping_mul(31) ^ upval.wrapping_mul(17) ^ shape) & 127) as usize
}
/// Reads a 64-bit word from linear memory.
#[inline(always)]
unsafe fn peek64(addr: u32) -> u64 {
    unsafe { *(addr as usize as *const u64) }
}
const DICT_PRIVATE_LEN: usize = 64;
/// One resolved private key for a closure upvalue on dictionary objects.
#[repr(C)]
#[derive(Clone, Copy)]
struct DictPrivateEntry {
    closure: u32,
    upval: u32,
    gc: u32,
    atom: u32,
    hint_idx: u32,
}
const NO_DICT_PRIVATE: DictPrivateEntry = DictPrivateEntry {
    closure: 0,
    upval: 0,
    gc: 0,
    atom: Atom::INVALID.0,
    hint_idx: 0,
};
static mut DICT_PRIVATE_CACHE: [DictPrivateEntry; DICT_PRIVATE_LEN] =
    [NO_DICT_PRIVATE; DICT_PRIVATE_LEN];
static mut DICT_PRIVATE_TOKEN: usize = 0;
#[inline(always)]
#[allow(static_mut_refs)]
fn dict_private_cache() -> &'static mut [DictPrivateEntry; DICT_PRIVATE_LEN] {
    let token = rt().calls.as_ptr() as usize;
    unsafe {
        if DICT_PRIVATE_TOKEN != token {
            DICT_PRIVATE_TOKEN = token;
            DICT_PRIVATE_CACHE.fill(NO_DICT_PRIVATE);
        }
        &mut DICT_PRIVATE_CACHE
    }
}
#[inline]
fn dict_private_place(closure: u32, upval: u32) -> usize {
    ((closure.wrapping_mul(31) ^ upval.wrapping_mul(17)) & (DICT_PRIVATE_LEN as u32 - 1)) as usize
}
/// Whether the entry holds a resolved key for this closure upvalue and GC epoch.
#[inline]
fn dict_private_hit(entry: DictPrivateEntry, closure: u32, upval: u32, gc: u32) -> bool {
    entry.atom != Atom::INVALID.0
        && entry.closure == closure
        && entry.upval == upval
        && entry.gc == gc
}
/// Writes `value` to the own slot at `offset` of `id`, growing outside storage when needed.
#[inline]
fn write_private_slot(vm: &mut Vm, id: ObjectId, offset: u16, value: Value) -> bool {
    let inline_cap = u16::from(vm.heap.inline_cap(id));
    if offset < inline_cap {
        vm.heap.set_inline_value(id, offset as u8, value);
        return true;
    }
    let index = u32::from(offset) - u32::from(inline_cap);
    if (index as usize) < vm.heap.outside_room(id) {
        return vm.heap.set_outside_value(id, index, value);
    }
    vm::write_own_slot(vm, id, offset, value).is_ok()
}
/// Reads a private data field via upvalue `upval_idx` of `closure`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_get_private(closure: u32, obj: u64, upval_idx: u32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    let shape = header.shape;
    let gc = vm.heap.gc_count() as u32;
    if shape == ShapeId::DICT {
        let cache = dict_private_cache();
        let slot = dict_private_place(closure, upval_idx);
        let cached = cache[slot];
        if dict_private_hit(cached, closure, upval_idx, gc) {
            let atom = Atom(cached.atom);
            let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
                return SENTINEL;
            };
            if let Some(entry) = dict.slots().get(cached.hint_idx as usize)
                && entry.atom == atom
            {
                return if entry.flags.is_accessor() || entry.value.is_empty() {
                    SENTINEL
                } else {
                    entry.value.to_bits()
                };
            }
            let Some(position) = dict.position(atom) else {
                return SENTINEL;
            };
            let Some(entry) = dict.slots().get(position) else {
                return SENTINEL;
            };
            if entry.flags.is_accessor() || entry.value.is_empty() {
                return SENTINEL;
            }
            let value = entry.value.to_bits();
            cache[slot].hint_idx = position as u32;
            return value;
        }
    }
    let place = shape
        .is_dynamic()
        .then(|| private_cache_place(closure, upval_idx, shape.0));
    if let Some(place) = place {
        let e = private_cache()[place];
        if e.shape != 0
            && e.closure == closure
            && e.upval == upval_idx
            && e.shape == shape.0
            && e.gc == gc
        {
            let value = vm::read_own_slot(vm, id, header, e.offset as u16);
            if !value.is_empty() {
                return value.to_bits();
            }
        }
    }
    let Some(key_val) = vm::upvalue_of(vm, closure, upval_idx as usize) else {
        return SENTINEL;
    };
    let Some(atom) = private_key_atom(key_val) else {
        return SENTINEL;
    };
    if crate::vm::call_cold::hidden_private(vm, atom) {
        return SENTINEL;
    }
    if shape == ShapeId::DICT {
        let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
            return SENTINEL;
        };
        let Some(position) = dict.position(atom) else {
            return SENTINEL;
        };
        let Some(entry) = dict.slots().get(position) else {
            return SENTINEL;
        };
        if entry.flags.is_accessor() || entry.value.is_empty() {
            return SENTINEL;
        }
        let value = entry.value.to_bits();
        dict_private_cache()[dict_private_place(closure, upval_idx)] = DictPrivateEntry {
            closure,
            upval: upval_idx,
            gc,
            atom: atom.0,
            hint_idx: position as u32,
        };
        return value;
    }
    let Some((flags, value, _)) = crate::vm::property::own_private(vm, id, atom) else {
        return SENTINEL;
    };
    if flags.is_accessor() || value.is_empty() {
        return SENTINEL;
    }
    if let Some(place) = place
        && let Some(slot) = vm.heap.shapes.lookup(shape, atom)
    {
        private_cache()[place] = PrivateEntry {
            closure,
            upval: upval_idx,
            shape: shape.0,
            gc,
            offset: u32::from(slot.offset),
            writable: u32::from(flags.is_writable()),
            _pad: [0; 2],
        };
    }
    value.to_bits()
}
/// Writes a private data field via upvalue `upval_idx` of `closure`, else 0.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_private(closure: u32, obj: u64, val: u64, upval_idx: u32) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return 0;
    };
    let value = Value::from_bits(val);
    let header = vm.heap.header(id);
    let shape = header.shape;
    let gc = vm.heap.gc_count() as u32;
    if shape == ShapeId::DICT {
        let cache = dict_private_cache();
        let slot = dict_private_place(closure, upval_idx);
        let cached = cache[slot];
        if dict_private_hit(cached, closure, upval_idx, gc) {
            let atom = Atom(cached.atom);
            let Some(mut dict) = vm.heap.dicts.get_raw_mut_storing(header.aux, value) else {
                return 0;
            };
            if dict.overwrite_at(cached.hint_idx as usize, atom, value) {
                return 1;
            }
            let Some(position) = dict.position(atom) else {
                return 0;
            };
            {
                let Some(entry) = dict.entry_mut(position) else {
                    return 0;
                };
                if entry.flags.is_accessor() || !entry.flags.is_writable() {
                    return 0;
                }
                entry.value = value;
            }
            drop(dict);
            cache[slot].hint_idx = position as u32;
            return 1;
        }
    }
    let place = shape
        .is_dynamic()
        .then(|| private_cache_place(closure, upval_idx, shape.0));
    if let Some(place) = place {
        let e = private_cache()[place];
        if e.shape != 0
            && e.closure == closure
            && e.upval == upval_idx
            && e.shape == shape.0
            && e.gc == gc
        {
            if e.writable == 0 {
                return 0;
            }
            return i32::from(write_private_slot(vm, id, e.offset as u16, value));
        }
    }
    let Some(key_val) = vm::upvalue_of(vm, closure, upval_idx as usize) else {
        return 0;
    };
    let Some(atom) = private_key_atom(key_val) else {
        return 0;
    };
    if crate::vm::call_cold::hidden_private(vm, atom) {
        return 0;
    }
    if shape == ShapeId::DICT {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut_storing(header.aux, value) else {
            return 0;
        };
        let Some(position) = dict.position(atom) else {
            return 0;
        };
        {
            let Some(entry) = dict.entry_mut(position) else {
                return 0;
            };
            if entry.flags.is_accessor() || !entry.flags.is_writable() {
                return 0;
            }
            entry.value = value;
        }
        drop(dict);
        dict_private_cache()[dict_private_place(closure, upval_idx)] = DictPrivateEntry {
            closure,
            upval: upval_idx,
            gc,
            atom: atom.0,
            hint_idx: position as u32,
        };
        return 1;
    }
    let Some(slot) = vm.heap.shapes.lookup(shape, atom) else {
        return 0;
    };
    if slot.flags.is_accessor() || !slot.flags.is_writable() {
        return 0;
    }
    if let Some(place) = place {
        private_cache()[place] = PrivateEntry {
            closure,
            upval: upval_idx,
            shape: shape.0,
            gc,
            offset: u32::from(slot.offset),
            writable: 1,
            _pad: [0; 2],
        };
    }
    i32::from(write_private_slot(vm, id, slot.offset, value))
}
/// The flags, slot needs and upvalue descriptors of a chunk.
fn child_chunk_meta(
    vm: &mut Vm,
    chunk: ChunkId,
) -> Option<(ChunkFlags, bool, smallvec::SmallVec<[UpvalueDesc; 8]>)> {
    if matches!(
        vm.chunks.get(chunk).map(|entry| &entry.storage),
        Some(ChunkStorage::Swapped(_))
    ) {
        vm.ensure_resident(chunk).ok()?;
    }
    if vm::is_stub(vm, chunk) && vm.gale_ready(chunk, Late::Instruction).is_err() {
        return None;
    }
    match &vm.chunks.get(chunk)?.storage {
        ChunkStorage::Resident(body) => Some((
            body.flags,
            body.expected_slots != 0,
            smallvec::SmallVec::from_slice(&body.upvalues),
        )),
        ChunkStorage::Lazy(id) => {
            let flags = ChunkFlags(vm.lazy_store.entry(*id)?.chunk_flags());
            Some((
                flags,
                false,
                smallvec::SmallVec::from_slice(vm.lazy_store.plan_descs(*id)),
            ))
        }
        _ => None,
    }
}
/// The chunk of `child_index` in `parent`, making a stub ready when needed.
fn closure_child(vm: &mut Vm, parent: ObjectId, child_index: u32) -> Option<ChunkId> {
    let header = vm.heap.header(parent);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let parent_chunk = crate::vm::upvalue::closure_chunk(header)?;
    if vm::is_stub(vm, parent_chunk) && vm.gale_ready(parent_chunk, Late::Instruction).is_err() {
        return None;
    }
    let child = vm
        .chunk_body(parent_chunk)
        .ok()?
        .child_chunks()
        .get(child_index as usize)
        .copied()?;
    Some(child)
}
/// The `[[HomeObject]]` that a closure for `child` inherits from `parent`.
fn child_home(vm: &mut Vm, parent: ObjectId, flags: ChunkFlags) -> Option<ObjectId> {
    if flags.has(ChunkFlags::ARROW) {
        crate::vm::upvalue::closure_home(vm, parent)
    } else {
        None
    }
}
/// The prototype with which `flags` function starts.
fn closure_proto(vm: &mut Vm, flags: ChunkFlags) -> Option<ObjectId> {
    let atom = match (
        flags.has(ChunkFlags::GENERATOR),
        flags.has(ChunkFlags::ASYNC),
    ) {
        (false, false) => return vm.intrinsics.function_proto,
        (false, true) => Atom::ASYNC_FUNCTION_PROTO,
        (true, false) => vm.atoms.intern("__ks_generator_func_proto"),
        (true, true) => vm.atoms.intern("__ks_async_gen_func_proto"),
    };
    vm.global_binding(atom)
        .and_then(|binding| binding.value.as_object())
        .or(vm.intrinsics.function_proto)
}
/// The slab class a closure of `flags` and `has_slots` needs.
fn closure_slab_class(flags: ChunkFlags, has_slots: bool) -> SlabClass {
    let ctor = flags.0 & (ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR) != 0;
    if has_slots || ctor {
        SlabClass::Class2
    } else {
        SlabClass::Class0
    }
}
/// The upvalue list handle of `closure`.
fn closure_upvalue_list(vm: &Vm, closure: ObjectId) -> Option<crate::heap::UpvalListId> {
    let header = vm.heap.header(closure);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let raw = header.payload as u32;
    if header.flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
        crate::heap::UpvalListId::from_raw(raw)
    } else {
        vm.heap.closures.get_raw(raw).map(|data| data.upvalues)
    }
}
/// Collects reused parent cells and closes local captures from `local_values`.
fn closed_upvalues(
    vm: &mut Vm,
    parent: ObjectId,
    descs: &[UpvalueDesc],
    local_values: &[Value],
) -> Option<crate::heap::UpvalListId> {
    if descs.is_empty() {
        return Some(crate::heap::UpvalListId::EMPTY);
    }
    if let [descriptor] = descs {
        let upval = if descriptor.is_local {
            let value = local_values.first().copied().unwrap_or(Value::UNDEFINED);
            vm.heap.alloc_upvalue(UpvalueCell::closed(value))
        } else {
            let list = closure_upvalue_list(vm, parent)?;
            *vm.heap
                .upval_lists
                .slice(list)
                .get(usize::from(descriptor.index))?
        };
        return Some(vm.heap.upval_lists.alloc_one(upval));
    }
    let mut parent_ids: smallvec::SmallVec<[crate::value::UpvalId; 8]> = smallvec::SmallVec::new();
    if descs.iter().any(|descriptor| !descriptor.is_local) {
        let list = closure_upvalue_list(vm, parent)?;
        let parent_upvals = vm.heap.upval_lists.slice(list);
        for descriptor in descs.iter().filter(|descriptor| !descriptor.is_local) {
            parent_ids.push(*parent_upvals.get(usize::from(descriptor.index))?);
        }
    }
    let mut ids: smallvec::SmallVec<[crate::value::UpvalId; 8]> =
        smallvec::SmallVec::with_capacity(descs.len());
    let mut parent_at = 0;
    for (k, descriptor) in descs.iter().enumerate() {
        let upval = if descriptor.is_local {
            let value = local_values.get(k).copied().unwrap_or(Value::UNDEFINED);
            vm.heap.alloc_upvalue(UpvalueCell::closed(value))
        } else {
            let upval = parent_ids[parent_at];
            parent_at += 1;
            upval
        };
        ids.push(upval);
    }
    Some(vm.heap.upval_lists.alloc_slice(&ids))
}
const CLOSURE_CACHE_LEN: usize = 128;
const INLINE_CLOSURE_DESCS: usize = 8;
#[derive(Clone, Copy)]
struct ClosureTemplate {
    child: ChunkId,
    flags: ChunkFlags,
    class: SlabClass,
    #[cfg_attr(feature = "gc_zeal", allow(dead_code))]
    proto: Option<ObjectId>,
    count: u8,
    has_non_local: bool,
    descs: [UpvalueDesc; INLINE_CLOSURE_DESCS],
}
#[derive(Clone, Copy)]
struct ClosureEntry {
    key: u64,
    lazy_compiled: u64,
    evictions: u32,
    template: ClosureTemplate,
}
struct ClosureCache {
    token: usize,
    entries: [Option<ClosureEntry>; CLOSURE_CACHE_LEN],
}
static mut CLOSURE_CACHE: ClosureCache = ClosureCache {
    token: 0,
    entries: [None; CLOSURE_CACHE_LEN],
};
fn closure_cache_mut() -> &'static mut ClosureCache {
    // SAFETY: single-threaded wasm runtime; closure cache holds only Copy metadata.
    unsafe { &mut *core::ptr::addr_of_mut!(CLOSURE_CACHE) }
}
pub(super) fn clear_closure_cache() {
    closure_cache_mut().token = 0;
}
/// Direct-mapped cache of child closure templates keyed by `(parent_chunk, child_index)`.
#[inline]
fn cached_closure_template(
    vm: &mut Vm,
    parent: ObjectId,
    child_index: u32,
) -> Option<ClosureTemplate> {
    let header = vm.heap.header(parent);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let parent_chunk = crate::vm::upvalue::closure_chunk(header)?;
    let token = rt().calls.as_ptr() as usize;
    let parent_raw = parent_chunk.0.get();
    let key = (u64::from(parent_raw) << 32) | u64::from(child_index);
    let slot =
        ((parent_raw as usize).wrapping_mul(31) ^ child_index as usize) & (CLOSURE_CACHE_LEN - 1);
    let cache = closure_cache_mut();
    if cache.token == token
        && let Some(cached) = cache.entries[slot]
        && cached.key == key
        && cached.lazy_compiled == vm.lazy_compiled
        && cached.evictions == vm.chunks.evictions()
    {
        return Some(cached.template);
    }
    fill_closure_template(vm, parent_chunk, child_index, token, key, slot)
}
#[cold]
#[inline(never)]
fn fill_closure_template(
    vm: &mut Vm,
    parent_chunk: ChunkId,
    child_index: u32,
    token: usize,
    key: u64,
    slot: usize,
) -> Option<ClosureTemplate> {
    if vm::is_stub(vm, parent_chunk) && vm.gale_ready(parent_chunk, Late::Instruction).is_err() {
        return None;
    }
    let child = vm
        .chunk_body(parent_chunk)
        .ok()?
        .child_chunks()
        .get(child_index as usize)
        .copied()?;
    let (flags, has_slots, descs_vec) = child_chunk_meta(vm, child)?;
    if descs_vec.len() > INLINE_CLOSURE_DESCS {
        return None;
    }
    let mut descs = [UpvalueDesc {
        is_local: false,
        index: 0,
    }; INLINE_CLOSURE_DESCS];
    let mut has_non_local = false;
    for (k, &d) in descs_vec.iter().enumerate() {
        descs[k] = d;
        has_non_local |= !d.is_local;
    }
    let template = ClosureTemplate {
        child,
        flags,
        class: closure_slab_class(flags, has_slots),
        proto: closure_proto(vm, flags),
        count: descs_vec.len() as u8,
        has_non_local,
        descs,
    };
    let cache = closure_cache_mut();
    if cache.token != token {
        cache.token = token;
        cache.entries = [None; CLOSURE_CACHE_LEN];
    }
    cache.entries[slot] = Some(ClosureEntry {
        key,
        lazy_compiled: vm.lazy_compiled,
        evictions: vm.chunks.evictions(),
        template,
    });
    Some(template)
}
/// Allocates a closure cell using `template`'s precomputed proto and class while GC rests.
#[inline(always)]
fn alloc_closure_template(
    vm: &mut Vm,
    template: &ClosureTemplate,
    list: crate::heap::UpvalListId,
    home: Option<ObjectId>,
) -> ObjectId {
    #[cfg(not(feature = "gc_zeal"))]
    if home.is_none() && template.class == SlabClass::Class0 {
        let (index, inline) = if list == crate::heap::UpvalListId::EMPTY {
            (0, false)
        } else {
            (list.raw(), true)
        };
        let payload = crate::vm::closure_payload(index, Some(template.child));
        if let Some(obj) = vm.heap.alloc_closure_cell(template.proto, payload, inline) {
            return obj;
        }
    }
    alloc_closure_with(
        vm,
        template.child,
        template.flags,
        template.class,
        list,
        home,
    )
}
/// Allocates a closure cell for `child` with `upvalues` and `home` while GC rests.
fn alloc_closure_with(
    vm: &mut Vm,
    child: ChunkId,
    flags: ChunkFlags,
    class: SlabClass,
    list: crate::heap::UpvalListId,
    home: Option<ObjectId>,
) -> ObjectId {
    let proto = closure_proto(vm, flags);
    let (index, inline) = if home.is_some() {
        let data = ClosureData {
            env: None,
            home,
            upvalues: list,
        };
        (vm.heap.alloc_closure(data), false)
    } else if list == crate::heap::UpvalListId::EMPTY {
        (0, false)
    } else {
        (list.raw(), true)
    };
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = proto;
    header.shape = ShapeId::EMPTY;
    header.flags |= crate::heap::FLAG_CALLABLE;
    if inline {
        header.flags |= crate::heap::FLAG_INLINE_UPVALS;
    }
    header.payload = crate::vm::closure_payload(index, Some(child));
    vm.heap.alloc_object(class, header)
}
/// Creates a closure for `child_index` of `closure` without a VM frame, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_new_closure(closure: u32, reg_base: u32, child_index: u32) -> u64 {
    let vm = vm();
    let Some(id) = ObjectId::from_raw(closure) else {
        return SENTINEL;
    };
    if let Some(template) = cached_closure_template(vm, id, child_index) {
        let home = child_home(vm, id, template.flags);
        if template.count == 0 && home.is_none() {
            let rests = vm.heap.rests(true);
            let obj = alloc_closure_template(vm, &template, crate::heap::UpvalListId::EMPTY, None);
            vm.heap.rests(rests);
            return Value::from_object(obj).to_bits();
        }
        return match crate::vm::upvalue::create_closure_with(
            vm,
            reg_base,
            id,
            template.child,
            None,
            home,
            template.class,
        ) {
            Ok(obj) => Value::from_object(obj).to_bits(),
            Err(_) => SENTINEL,
        };
    }
    let Some(child) = closure_child(vm, id, child_index) else {
        return SENTINEL;
    };
    let Some((flags, has_slots, _)) = child_chunk_meta(vm, child) else {
        return SENTINEL;
    };
    let class = closure_slab_class(flags, has_slots);
    let home = child_home(vm, id, flags);
    match crate::vm::upvalue::create_closure_with(vm, reg_base, id, child, None, home, class) {
        Ok(obj) => Value::from_object(obj).to_bits(),
        Err(_) => SENTINEL,
    }
}
/// Creates a closure whose local captures close at once, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_new_closure_closed(closure: u32, reg_base: u32, child_index: u32) -> u64 {
    let vm = vm();
    if vm.open_upvals_top > reg_base {
        return h_new_closure(closure, reg_base, child_index);
    }
    let Some(id) = ObjectId::from_raw(closure) else {
        return SENTINEL;
    };
    if let Some(template) = cached_closure_template(vm, id, child_index) {
        let home = child_home(vm, id, template.flags);
        let count = usize::from(template.count);
        let rests = vm.heap.rests(true);
        let list = if count == 0 {
            crate::heap::UpvalListId::EMPTY
        } else if count == 1 {
            let d = template.descs[0];
            let upval = if d.is_local {
                let slot = reg_base.saturating_add(u32::from(d.index));
                let value = vm
                    .regs
                    .get(slot as usize)
                    .copied()
                    .unwrap_or(Value::UNDEFINED);
                vm.heap.alloc_upvalue(UpvalueCell::closed(value))
            } else {
                let Some(plist) = closure_upvalue_list(vm, id) else {
                    vm.heap.rests(rests);
                    return SENTINEL;
                };
                let Some(&upval) = vm.heap.upval_lists.slice(plist).get(usize::from(d.index))
                else {
                    vm.heap.rests(rests);
                    return SENTINEL;
                };
                upval
            };
            vm.heap.upval_lists.alloc_one(upval)
        } else {
            let parent_list = if template.has_non_local {
                let Some(plist) = closure_upvalue_list(vm, id) else {
                    vm.heap.rests(rests);
                    return SENTINEL;
                };
                Some(plist)
            } else {
                None
            };
            let mut ids = [crate::value::UpvalId(core::num::NonZeroU32::MIN); INLINE_CLOSURE_DESCS];
            for (out_id, &d) in ids.iter_mut().zip(&template.descs).take(count) {
                *out_id = if d.is_local {
                    let slot = reg_base.saturating_add(u32::from(d.index));
                    let value = vm
                        .regs
                        .get(slot as usize)
                        .copied()
                        .unwrap_or(Value::UNDEFINED);
                    vm.heap.alloc_upvalue(UpvalueCell::closed(value))
                } else {
                    let plist = parent_list.expect("checked parent list");
                    let Some(&upval) = vm.heap.upval_lists.slice(plist).get(usize::from(d.index))
                    else {
                        vm.heap.rests(rests);
                        return SENTINEL;
                    };
                    upval
                };
            }
            vm.heap.upval_lists.alloc_slice(&ids[..count])
        };
        let object = alloc_closure_template(vm, &template, list, home);
        vm.heap.rests(rests);
        return Value::from_object(object).to_bits();
    }
    new_closure_closed_slow(vm, id, reg_base, child_index)
}
#[cold]
#[inline(never)]
fn new_closure_closed_slow(vm: &mut Vm, id: ObjectId, reg_base: u32, child_index: u32) -> u64 {
    let Some(child) = closure_child(vm, id, child_index) else {
        return SENTINEL;
    };
    let Some((flags, has_slots, descs)) = child_chunk_meta(vm, child) else {
        return SENTINEL;
    };
    let class = closure_slab_class(flags, has_slots);
    let home = child_home(vm, id, flags);
    let local_values: smallvec::SmallVec<[Value; 8]> = descs
        .iter()
        .map(|descriptor| {
            let slot = reg_base.saturating_add(u32::from(descriptor.index));
            vm.regs
                .get(slot as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED)
        })
        .collect();
    let rests = vm.heap.rests(true);
    let Some(list) = closed_upvalues(vm, id, &descs, &local_values) else {
        vm.heap.rests(rests);
        return SENTINEL;
    };
    let object = alloc_closure_with(vm, child, flags, class, list, home);
    vm.heap.rests(rests);
    Value::from_object(object).to_bits()
}
/// Builds the unmapped `arguments` object of the frame whose arguments are at `reg_base` in the
/// registers, `count` of them, for the closure `closure`. Flags: bit 0 strict, bit 1 sloppy with
/// non-simple parameters. Returns `SENTINEL` when the engine must do it.
#[unsafe(no_mangle)]
pub extern "C" fn h_create_arguments(reg_base: u32, count: u32, closure: u32, flags: u32) -> u64 {
    let Some(closure) = ObjectId::from_raw(closure) else {
        return SENTINEL;
    };
    let Ok(count) = u16::try_from(count) else {
        return SENTINEL;
    };
    let frame = CallFrame::new(
        ChunkId::new(core::num::NonZeroU32::MIN),
        closure,
        0,
        reg_base,
        0,
        count,
        if flags & 1 != 0 { FRAME_IS_STRICT } else { 0 },
        u16::MAX,
        reg_base.saturating_add(1 + u32::from(count)),
        0,
        0,
        0,
    );
    let payload = if flags & 2 != 0 {
        crate::vm::arguments::RESTRICTED_CALLEE
    } else {
        0
    };
    let (vm, host) = (vm(), host());
    match crate::vm::arguments::create(vm, host, reg_base as usize, frame, payload) {
        Ok(value) => value.to_bits(),
        Err(_) => SENTINEL,
    }
}
/// Creates a closure from captured values spilled at `scratch_at`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_new_closure_vals(
    closure: u32,
    child_index: u32,
    scratch_at: u32,
    count: u32,
) -> u64 {
    let vm = vm();
    let Some(id) = ObjectId::from_raw(closure) else {
        return SENTINEL;
    };
    if let Some(template) = cached_closure_template(vm, id, child_index) {
        if u32::from(template.count) != count {
            return SENTINEL;
        }
        let home = child_home(vm, id, template.flags);
        let n = count as usize;
        let rests = vm.heap.rests(true);
        let list = if n == 0 {
            crate::heap::UpvalListId::EMPTY
        } else if n == 1 {
            let d = template.descs[0];
            let upval = if d.is_local {
                // SAFETY: compiled code spilled `count` Values at `scratch_at` in linear memory.
                let value = Value::from_bits(unsafe { peek64(scratch_at) });
                vm.heap.alloc_upvalue(UpvalueCell::closed(value))
            } else {
                let Some(plist) = closure_upvalue_list(vm, id) else {
                    vm.heap.rests(rests);
                    return SENTINEL;
                };
                let Some(&upval) = vm.heap.upval_lists.slice(plist).get(usize::from(d.index))
                else {
                    vm.heap.rests(rests);
                    return SENTINEL;
                };
                upval
            };
            vm.heap.upval_lists.alloc_one(upval)
        } else {
            let parent_list = if template.has_non_local {
                let Some(plist) = closure_upvalue_list(vm, id) else {
                    vm.heap.rests(rests);
                    return SENTINEL;
                };
                Some(plist)
            } else {
                None
            };
            let mut ids = [crate::value::UpvalId(core::num::NonZeroU32::MIN); INLINE_CLOSURE_DESCS];
            for (k, (out_id, &d)) in ids.iter_mut().zip(&template.descs).take(n).enumerate() {
                *out_id = if d.is_local {
                    // SAFETY: compiled code spilled `count` Values at `scratch_at` in linear memory.
                    let value = Value::from_bits(unsafe { peek64(scratch_at + 8 * k as u32) });
                    vm.heap.alloc_upvalue(UpvalueCell::closed(value))
                } else {
                    let plist = parent_list.expect("checked parent list");
                    let Some(&upval) = vm.heap.upval_lists.slice(plist).get(usize::from(d.index))
                    else {
                        vm.heap.rests(rests);
                        return SENTINEL;
                    };
                    upval
                };
            }
            vm.heap.upval_lists.alloc_slice(&ids[..n])
        };
        let object = alloc_closure_template(vm, &template, list, home);
        vm.heap.rests(rests);
        return Value::from_object(object).to_bits();
    }
    let Some(child) = closure_child(vm, id, child_index) else {
        return SENTINEL;
    };
    let Some((flags, has_slots, descs)) = child_chunk_meta(vm, child) else {
        return SENTINEL;
    };
    if descs.len() != count as usize {
        return SENTINEL;
    }
    let class = closure_slab_class(flags, has_slots);
    let home = child_home(vm, id, flags);
    let mut local_values: smallvec::SmallVec<[Value; 8]> =
        smallvec::SmallVec::with_capacity(descs.len());
    for (k, descriptor) in descs.iter().enumerate() {
        let value = if descriptor.is_local {
            // SAFETY: compiled code spilled `count` Values at `scratch_at` in linear memory.
            Value::from_bits(unsafe { peek64(scratch_at + 8 * k as u32) })
        } else {
            Value::UNDEFINED
        };
        local_values.push(value);
    }
    let rests = vm.heap.rests(true);
    let Some(list) = closed_upvalues(vm, id, &descs, &local_values) else {
        vm.heap.rests(rests);
        return SENTINEL;
    };
    let object = alloc_closure_with(vm, child, flags, class, list, home);
    vm.heap.rests(rests);
    Value::from_object(object).to_bits()
}
/// Closes open upvalues of a scope from `start_reg`, else wide slots from `payload`.
#[unsafe(no_mangle)]
pub extern "C" fn h_close_scope(reg_base: u32, start_reg: u32, payload: u32) {
    crate::vm::upvalue::close_scope_upvalues(vm(), reg_base, start_reg as u8, payload);
}
/// Appends string `rhs` to mutable local string `lhs`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_append_local(lhs: u64, rhs: u64) -> u64 {
    let vm = vm();
    let (Some(l), Some(r)) = (
        Value::from_bits(lhs).as_string(),
        Value::from_bits(rhs).as_string(),
    ) else {
        return SENTINEL;
    };
    match vm.heap.strings.append_local(l, r) {
        Ok(out) => Value::from_string(out).to_bits(),
        Err(_) => SENTINEL,
    }
}
/// Seals any open mutable string tail after a local append loop.
#[unsafe(no_mangle)]
pub extern "C" fn h_seal_tail() {
    vm().heap.strings.seal_tail();
}
/// `text.indexOf(pat, from)`, or -1 when not found and -2 for the interpreter.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_index_of(this: u64, pat: u64, from: i32) -> i32 {
    let vm = vm();
    let (Some(id), Some(search)) = (
        Value::from_bits(this).as_string(),
        Value::from_bits(pat).as_string(),
    ) else {
        return -2;
    };
    let fast = match (vm.heap.strings.text(id), vm.heap.strings.text(search)) {
        (Some(crate::string::Text::Latin1(hay)), Some(crate::string::Text::Latin1(needle))) => {
            let start = (from.max(0) as usize).min(hay.len());
            let found = if needle.is_empty() {
                Some(start)
            } else if needle.len() > hay.len() - start {
                None
            } else if needle.len() == 1 {
                crate::builtins::string_ops::find_byte(&hay[start..], needle[0]).map(|r| start + r)
            } else {
                crate::builtins::string_ops::find_bytes(&hay[start..], needle).map(|r| start + r)
            };
            let end = found.map_or(hay.len(), |i| i + needle.len());
            Some((found, end.saturating_sub(start) as u64))
        }
        _ => None,
    };
    if let Some((found, work)) = fast {
        if vm.fuel != u64::MAX && vm.charge_work(work).is_err() {
            return -2;
        }
        return found.map_or(-1, |i| i as i32);
    }
    // Ropes and UTF-16 go through the general kernel, which may flatten and allocate.
    let work = u64::from(vm.heap.strings.len(id)).saturating_sub(from.max(0) as u64);
    if vm.fuel != u64::MAX && vm.charge_work(work).is_err() {
        return -2;
    }
    match crate::builtins::string_ops::index_of(&mut vm.heap, id, search, i64::from(from)) {
        Some(i) => i as i32,
        None => -1,
    }
}
/// `text.startsWith(pat)` or `text.endsWith(pat)`, or -1 for the interpreter.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_affix(this: u64, pat: u64, ends: i32) -> i32 {
    let vm = vm();
    let (Some(id), Some(search)) = (
        Value::from_bits(this).as_string(),
        Value::from_bits(pat).as_string(),
    ) else {
        return -1;
    };
    if let (Some(crate::string::Text::Latin1(hay)), Some(crate::string::Text::Latin1(needle))) =
        (vm.heap.strings.text(id), vm.heap.strings.text(search))
    {
        return i32::from(if ends != 0 {
            hay.ends_with(needle)
        } else {
            hay.starts_with(needle)
        });
    }
    // Ropes and UTF-16 go through the general kernel, which may flatten and allocate.
    let len = u64::from(vm.heap.strings.len(id));
    if vm.fuel != u64::MAX && vm.charge_work(len).is_err() {
        return -1;
    }
    use crate::builtins::string_ops as ops;
    i32::from(if ends != 0 {
        ops::ends_with(&mut vm.heap, id, search, len as i64)
    } else {
        ops::starts_with(&mut vm.heap, id, search, 0)
    })
}
/// `slice`, `substring` or `substr` by `mode`, or `SENTINEL` when the receiver is not a string.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_slice(this: u64, start: i32, end: i32, mode: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(this).as_string() else {
        return SENTINEL;
    };
    let fast = start >= 0 && (matches!(mode, 0 | 2 | 4) || (matches!(mode, 1 | 3 | 5) && end >= 0));
    if !fast {
        return __slow_h_str_slice(this, start, end, mode);
    }
    let len = vm.heap.strings.len(id);
    let s = (start as u32).min(len);
    let (s, e) = match mode {
        0 | 2 | 4 => (s, len),
        1 => (s, (end as u32).min(len)),
        3 => {
            let e = (end as u32).min(len);
            if s > e { (e, s) } else { (s, e) }
        }
        _ => {
            let take = (end as u32).min(len - s);
            (s, s + take)
        }
    };
    let piece = if e <= s {
        StringId::EMPTY
    } else if s == 0 && e == len {
        id
    } else {
        vm.heap.strings.slice(id, s, e - s)
    };
    Value::from_string(piece).to_bits()
}
/// Slices with a negative index or reversed range, kept out of the hot path.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_str_slice(this: u64, start: i32, end: i32, mode: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(this).as_string() else {
        return SENTINEL;
    };
    let len = vm.heap.strings.len(id) as i64;
    let rel = |v: i64| if v < 0 { (len + v).max(0) } else { v.min(len) };
    let (s, e) = match mode {
        0 | 1 => {
            let s = rel(i64::from(start));
            let e = if mode == 1 { rel(i64::from(end)) } else { len };
            (s, e)
        }
        2 | 3 => {
            let mut s = i64::from(start).max(0).min(len);
            let mut e = if mode == 3 {
                i64::from(end).max(0).min(len)
            } else {
                len
            };
            if s > e {
                core::mem::swap(&mut s, &mut e);
            }
            (s, e)
        }
        _ => {
            let s = rel(i64::from(start));
            let e = if mode == 5 {
                let take = i64::from(end).max(0).min(len - s);
                s + take
            } else {
                len
            };
            (s, e)
        }
    };
    let (s, e) = (s as u32, e as u32);
    let piece = if e <= s {
        StringId::EMPTY
    } else if s == 0 && e as i64 == len {
        id
    } else {
        vm.heap.strings.slice(id, s, e - s)
    };
    Value::from_string(piece).to_bits()
}
/// Result of folding short ASCII text into a buffer.
enum AsciiCase {
    Fallback,
    Unchanged,
    Changed(usize),
}
/// Folds short ASCII Latin-1 text into `buf`; `Fallback` when it is not short ASCII.
#[inline]
fn ascii_case(bytes: &[u8], upper: i32, buf: &mut [core::mem::MaybeUninit<u8>; 128]) -> AsciiCase {
    if bytes.len() > 128 {
        return AsciiCase::Fallback;
    }
    let (from, delta) = if upper != 0 {
        (b'a', 0xE0u8)
    } else {
        (b'A', 0x20u8)
    };
    let mut changed = false;
    for (&b, cell) in bytes.iter().zip(&mut buf[..bytes.len()]) {
        if b >= 128 {
            return AsciiCase::Fallback;
        }
        if b.wrapping_sub(from) < 26 {
            changed = true;
            cell.write(b.wrapping_add(delta));
        } else {
            cell.write(b);
        }
    }
    if changed {
        AsciiCase::Changed(bytes.len())
    } else {
        AsciiCase::Unchanged
    }
}
/// `text.toUpperCase()` or `text.toLowerCase()`, or `SENTINEL` when not a string.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_case(this: u64, upper: i32) -> u64 {
    let Some(id) = Value::from_bits(this).as_string() else {
        return SENTINEL;
    };
    if id == StringId::EMPTY {
        return this;
    }
    let raw = id.0;
    if (1..=128).contains(&raw) {
        let b = (raw - 1) as u8;
        let flip = if upper != 0 {
            b.is_ascii_lowercase()
        } else {
            b.is_ascii_uppercase()
        };
        if !flip {
            return this;
        }
        let piece = StringId(u32::from(b ^ 0x20) + 1);
        return Value::from_string(piece).to_bits();
    }
    let vm = vm();
    let Some(data) = vm.heap.strings.get(id) else {
        return __slow_h_str_case(this, upper);
    };
    let bytes = match data {
        crate::string::JsStringData::AsciiShort { .. }
        | crate::string::JsStringData::AsciiLong { .. } => data.ascii_bytes().unwrap_or(&[]),
        crate::string::JsStringData::Latin1 { bytes, .. } => &bytes[..],
        _ => return __slow_h_str_case(this, upper),
    };
    let from = if upper != 0 { b'a' } else { b'A' };
    let mut slow = false;
    for &b in bytes {
        if b >= 0x80 || b.wrapping_sub(from) < 26 {
            slow = true;
            break;
        }
    }
    if slow {
        return __slow_h_str_case(this, upper);
    }
    this
}
/// String casing for non-ASCII, changed or non-flat text, kept out of the hot path.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_str_case(this: u64, upper: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(this).as_string() else {
        return SENTINEL;
    };
    let mut buf = [core::mem::MaybeUninit::<u8>::uninit(); 128];
    let fold = match vm.heap.strings.text(id) {
        Some(crate::string::Text::Latin1(bytes)) => ascii_case(bytes, upper, &mut buf),
        _ => AsciiCase::Fallback,
    };
    match fold {
        AsciiCase::Unchanged => this,
        AsciiCase::Changed(len) => {
            if vm.fuel != u64::MAX && vm.charge_work(len as u64).is_err() {
                return SENTINEL;
            }
            // SAFETY: `ascii_case` wrote all `len` bytes above and len is at most 128.
            let out = unsafe { core::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), len) };
            let piece = vm.heap.strings.intern_ascii(out);
            Value::from_string(piece).to_bits()
        }
        AsciiCase::Fallback => {
            // Ropes, UTF-16 and long or non-ASCII text go through the general kernel.
            if vm.fuel != u64::MAX && vm.charge_work(u64::from(vm.heap.strings.len(id))).is_err() {
                return SENTINEL;
            }
            let result = if upper != 0 {
                crate::builtins::string_ops::to_upper_case(&mut vm.heap, id)
            } else {
                crate::builtins::string_ops::to_lower_case(&mut vm.heap, id)
            };
            match result {
                Ok(piece) => Value::from_string(piece).to_bits(),
                Err(_) => SENTINEL,
            }
        }
    }
}
/// Pushes every index of `hay` whose byte equals `byte` into `starts`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn scan_byte_positions(hay: &[u8], byte: u8, starts: &mut smallvec::SmallVec<[u32; 32]>) {
    use core::arch::wasm32::{u8x16_bitmask, u8x16_eq, u8x16_splat, v128_load};
    let len = hay.len();
    let mut i = 0usize;
    if len >= 16 {
        let target = u8x16_splat(byte);
        let ptr = hay.as_ptr();
        while i + 16 <= len {
            let vector = unsafe { v128_load(ptr.add(i).cast()) };
            let mut mask = u32::from(u8x16_bitmask(u8x16_eq(vector, target)));
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                starts.push((i + bit) as u32);
                mask &= mask - 1;
            }
            i += 16;
        }
    }
    while let Some(at) = crate::builtins::string_ops::find_byte(&hay[i..], byte) {
        starts.push((i + at) as u32);
        i += at + 1;
    }
}
/// Pushes every index of `hay` whose byte equals `byte` into `starts`.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn scan_byte_positions(hay: &[u8], byte: u8, starts: &mut smallvec::SmallVec<[u32; 32]>) {
    let mut from = 0usize;
    while let Some(at) = crate::builtins::string_ops::find_byte(&hay[from..], byte) {
        starts.push((from + at) as u32);
        from += at + 1;
    }
}
/// The string of `input` from `start` to `end`, preferring canonical one-byte ASCII ids.
#[inline]
fn split_piece(vm: &mut Vm, input: StringId, start: u32, end: u32) -> Value {
    let len = end.saturating_sub(start);
    let piece = if len == 0 {
        StringId::EMPTY
    } else {
        vm.heap.strings.slice(input, start, len)
    };
    Value::from_string(piece)
}
/// Piece `index` of `text.split(sep)` for string arguments, or `SENTINEL` to fall back.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_split_at(this: u64, sep: u64, index: i32) -> u64 {
    let vm = vm();
    let (Some(input), Some(pat_id)) = (
        Value::from_bits(this).as_string(),
        Value::from_bits(sep).as_string(),
    ) else {
        return SENTINEL;
    };
    if index < 0 {
        return Value::UNDEFINED.to_bits();
    }
    if vm.fuel != u64::MAX
        && vm
            .charge_work(u64::from(vm.heap.strings.len(input)))
            .is_err()
    {
        return SENTINEL;
    }
    enum At {
        Undefined,
        Whole,
        Empty,
        Char(u8),
        Piece(u32, u32),
    }
    let target = index as usize;
    let fast = match (vm.heap.strings.text(input), vm.heap.strings.text(pat_id)) {
        (Some(crate::string::Text::Latin1(hay)), Some(crate::string::Text::Latin1(pat))) => {
            if pat.is_empty() {
                if target >= hay.len() {
                    Some(At::Undefined)
                } else {
                    let b = hay[target];
                    if b < 128 {
                        return Value::from_string(StringId(u32::from(b) + 1)).to_bits();
                    }
                    Some(At::Piece(target as u32, target as u32 + 1))
                }
            } else {
                let step = pat.len();
                let len = hay.len();
                let mut from = 0usize;
                let mut piece = 0usize;
                let span = loop {
                    let found = if step == 1 {
                        crate::builtins::string_ops::find_byte(&hay[from..], pat[0])
                    } else {
                        crate::builtins::string_ops::find_bytes(&hay[from..], pat)
                    };
                    match found {
                        Some(rel) => {
                            let at = from + rel;
                            if piece == target {
                                break Some((from as u32, at as u32));
                            }
                            piece += 1;
                            from = at + step;
                        }
                        None => break (piece == target).then_some((from as u32, len as u32)),
                    }
                };
                Some(match span {
                    None => At::Undefined,
                    Some((0, end)) if end as usize == len => At::Whole,
                    Some((start, end)) if start == end => At::Empty,
                    Some((start, end)) if end - start == 1 && hay[start as usize] < 128 => {
                        At::Char(hay[start as usize])
                    }
                    Some((start, end)) => At::Piece(start, end),
                })
            }
        }
        _ => None,
    };
    let Some(at) = fast else {
        return SENTINEL;
    };
    match at {
        At::Undefined => Value::UNDEFINED.to_bits(),
        At::Whole => this,
        At::Empty => Value::from_string(StringId::EMPTY).to_bits(),
        At::Char(b) => Value::from_string(StringId(u32::from(b) + 1)).to_bits(),
        At::Piece(start, end) => split_piece(vm, input, start, end).to_bits(),
    }
}
/// `text.split(sep)` for a string separator, or `SENTINEL` when an argument is not a string.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_split(this: u64, sep: u64) -> u64 {
    let vm = vm();
    let (Some(input), Some(pat_id)) = (
        Value::from_bits(this).as_string(),
        Value::from_bits(sep).as_string(),
    ) else {
        return SENTINEL;
    };
    if vm.fuel != u64::MAX
        && vm
            .charge_work(u64::from(vm.heap.strings.len(input)))
            .is_err()
    {
        return SENTINEL;
    }
    let cached = crate::builtins::string::extra::split_shortcut_pair(vm, input, pat_id);
    if !cached.is_empty() {
        return cached.to_bits();
    }
    enum Fast {
        Parts(Vec<Value>),
        Two(u32, u32),
        Scan(smallvec::SmallVec<[u32; 32]>, u32, u32),
        Whole,
    }
    let fast = match (vm.heap.strings.text(input), vm.heap.strings.text(pat_id)) {
        (Some(crate::string::Text::Latin1(hay)), Some(crate::string::Text::Latin1(pat))) => {
            if pat.is_empty() {
                if hay.is_empty() {
                    Some(Fast::Parts(Vec::new()))
                } else if hay.iter().all(|&b| b < 128) {
                    let parts = hay
                        .iter()
                        .map(|&b| Value::from_string(StringId(u32::from(b) + 1)))
                        .collect();
                    Some(Fast::Parts(parts))
                } else {
                    None
                }
            } else {
                let step = pat.len();
                if step == 1 && hay.len() < 16 {
                    match crate::builtins::string_ops::find_byte(hay, pat[0]) {
                        None => Some(Fast::Whole),
                        Some(first) => {
                            let mut starts: smallvec::SmallVec<[u32; 32]> =
                                smallvec::SmallVec::new();
                            starts.push(first as u32);
                            let find = crate::builtins::string_ops::find_byte;
                            let mut from = first + 1;
                            while let Some(rel) = find(&hay[from..], pat[0]) {
                                let at = from + rel;
                                starts.push(at as u32);
                                from = at + 1;
                            }
                            if starts.len() == 1 {
                                Some(Fast::Two(first as u32, hay.len() as u32))
                            } else {
                                Some(Fast::Scan(starts, hay.len() as u32, step as u32))
                            }
                        }
                    }
                } else {
                    let mut starts: smallvec::SmallVec<[u32; 32]> = smallvec::SmallVec::new();
                    if step == 1 {
                        scan_byte_positions(hay, pat[0], &mut starts);
                    } else if let Some(first) = crate::builtins::string_ops::find_bytes(hay, pat) {
                        starts.push(first as u32);
                        let mut from = first + step;
                        loop {
                            let found = crate::builtins::string_ops::find_bytes(&hay[from..], pat);
                            let Some(at) = found else { break };
                            starts.push((from + at) as u32);
                            from += at + step;
                        }
                    }
                    if starts.is_empty() {
                        Some(Fast::Whole)
                    } else {
                        Some(Fast::Scan(starts, hay.len() as u32, step as u32))
                    }
                }
            }
        }
        _ => None,
    };
    if let Some(fast) = fast {
        match fast {
            Fast::Parts(parts) => {
                if vm.fuel != u64::MAX && vm.charge_work(parts.len() as u64).is_err() {
                    return SENTINEL;
                }
                return super::pure::new_array(vm, parts);
            }
            Fast::Two(first, len) => {
                let parts = vec![
                    split_piece(vm, input, 0, first),
                    split_piece(vm, input, first + 1, len),
                ];
                return super::pure::new_array(vm, parts);
            }
            Fast::Whole => {
                return super::pure::new_array(vm, vec![Value::from_string(input)]);
            }
            Fast::Scan(starts, len, step) => {
                let mut parts = Vec::with_capacity(starts.len() + 1);
                let mut from = 0u32;
                for &at in &starts {
                    parts.push(split_piece(vm, input, from, at));
                    from = at + step;
                }
                parts.push(split_piece(vm, input, from, len));
                return super::pure::new_array(vm, parts);
            }
        }
    }
    let parts =
        crate::builtins::string_ops::split_str(&mut vm.heap, input, Some(pat_id), usize::MAX);
    if vm.fuel != u64::MAX && vm.charge_work(parts.len() as u64).is_err() {
        return SENTINEL;
    }
    super::pure::new_array(vm, parts)
}
/// Writes one `text.split(sep)` piece at `out` and the next position at `out + 8`.
/// Returns 1 for a piece, 0 when done, or -1 to fall back.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_split_next(text: u64, sep: u64, pos: i32, out: u32) -> i32 {
    if pos < 0 {
        return -1;
    }
    let (Some(text_id), Some(sep_id)) = (
        Value::from_bits(text).as_string(),
        Value::from_bits(sep).as_string(),
    ) else {
        return -1;
    };
    if sep_id == StringId::EMPTY {
        return -1;
    }
    let vm = vm();
    if !(1..=128).contains(&sep_id.0) {
        return __slow_h_str_split_next(text, sep, pos, out);
    }
    let from = pos as usize;
    let sep_byte = (sep_id.0 - 1) as u8;
    let (t_len, end, next_pos, single) = {
        let Some(data) = vm.heap.strings.get(text_id) else {
            return __slow_h_str_split_next(text, sep, pos, out);
        };
        let hay = match data {
            crate::string::JsStringData::AsciiShort { .. }
            | crate::string::JsStringData::AsciiLong { .. } => data.ascii_bytes().unwrap_or(&[]),
            crate::string::JsStringData::Latin1 { bytes, .. } => &bytes[..],
            _ => return __slow_h_str_split_next(text, sep, pos, out),
        };
        let t_len = hay.len();
        if from > t_len {
            return 0;
        }
        let (end, next_pos) = if from == t_len {
            (t_len, t_len + 1)
        } else {
            match crate::builtins::string_ops::find_byte(&hay[from..], sep_byte) {
                Some(rel) => (from + rel, from + rel + 1),
                None => (t_len, t_len + 1),
            }
        };
        let single = if end - from == 1 && hay[from] < 128 {
            Some(hay[from])
        } else {
            None
        };
        (t_len, end, next_pos, single)
    };
    let piece = if from == 0 && end == t_len {
        text_id
    } else if from == end {
        StringId::EMPTY
    } else if let Some(b) = single {
        StringId(u32::from(b) + 1)
    } else {
        vm.heap
            .strings
            .slice(text_id, pos as u32, (end - from) as u32)
    };
    unsafe {
        poke64(out, Value::from_string(piece).to_bits());
        poke32(out + 8, next_pos as u32);
    }
    1
}
/// Split step when the single-byte flat fast path does not apply.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_str_split_next(text: u64, sep: u64, pos: i32, out: u32) -> i32 {
    if pos < 0 {
        return -1;
    }
    let vm = vm();
    let (Some(text_id), Some(sep_id)) = (
        Value::from_bits(text).as_string(),
        Value::from_bits(sep).as_string(),
    ) else {
        return -1;
    };
    if sep_id == StringId::EMPTY {
        return -1;
    }
    let from = pos as usize;
    let (t_len, end, next_pos) = {
        let (Some(crate::string::Text::Latin1(hay)), Some(crate::string::Text::Latin1(pat))) =
            (vm.heap.strings.text(text_id), vm.heap.strings.text(sep_id))
        else {
            return -1;
        };
        if pat.is_empty() {
            return -1;
        }
        let t_len = hay.len();
        if from > t_len {
            return 0;
        }
        if from == t_len {
            (t_len, t_len, t_len + 1)
        } else {
            let found = match pat {
                [byte] => crate::builtins::string_ops::find_byte(&hay[from..], *byte),
                _ => crate::builtins::string_ops::find_bytes(&hay[from..], pat),
            };
            match found {
                Some(rel) => {
                    let end = from + rel;
                    (t_len, end, end + pat.len())
                }
                None => (t_len, t_len, t_len + 1),
            }
        }
    };
    let piece = if from == 0 && end == t_len {
        text_id
    } else if from == end {
        StringId::EMPTY
    } else {
        vm.heap
            .strings
            .slice(text_id, pos as u32, (end - from) as u32)
    };
    unsafe {
        poke64(out, Value::from_string(piece).to_bits());
        poke32(out + 8, next_pos as u32);
    }
    1
}
/// `text.replace(pat, tpl)` for flat Latin-1 strings without a `$` template, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_replace(this: u64, pat: u64, repl: u64) -> u64 {
    let vm = vm();
    let (Some(input), Some(pat_id), Some(tpl_id)) = (
        Value::from_bits(this).as_string(),
        Value::from_bits(pat).as_string(),
        Value::from_bits(repl).as_string(),
    ) else {
        return SENTINEL;
    };
    let mut stack = [0u8; 128];
    let mut heap: Option<Vec<u8>> = None;
    let (work, out_len) = 'fast: {
        let (
            Some(crate::string::Text::Latin1(hay)),
            Some(crate::string::Text::Latin1(pat)),
            Some(crate::string::Text::Latin1(tpl)),
        ) = (
            vm.heap.strings.text(input),
            vm.heap.strings.text(pat_id),
            vm.heap.strings.text(tpl_id),
        )
        else {
            return SENTINEL;
        };
        if pat.is_empty() || crate::builtins::string_ops::find_byte(tpl, b'$').is_some() {
            return SENTINEL;
        }
        let Some(at) = crate::builtins::string_ops::find_bytes(hay, pat) else {
            break 'fast (hay.len() as u64, usize::MAX);
        };
        let out_len = hay.len() - pat.len() + tpl.len();
        if out_len > crate::string::MAX_STRING_UNITS as usize {
            return SENTINEL;
        }
        if out_len <= stack.len() {
            stack[..at].copy_from_slice(&hay[..at]);
            stack[at..at + tpl.len()].copy_from_slice(tpl);
            stack[at + tpl.len()..out_len].copy_from_slice(&hay[at + pat.len()..]);
        } else {
            let mut out = Vec::with_capacity(out_len);
            out.extend_from_slice(&hay[..at]);
            out.extend_from_slice(tpl);
            out.extend_from_slice(&hay[at + pat.len()..]);
            heap = Some(out);
        }
        ((hay.len() + at + tpl.len()) as u64, out_len)
    };
    if vm.fuel != u64::MAX && vm.charge_work(work).is_err() {
        return SENTINEL;
    }
    if out_len == usize::MAX {
        return this;
    }
    let piece = match heap {
        Some(out) => vm.heap.strings.adopt_latin1(out),
        None => vm.heap.strings.intern_latin1(&stack[..out_len]),
    };
    Value::from_string(piece).to_bits()
}
/// The source and flags bits of the RegExp literal constants `pat` and `flags`.
fn regexp_literal_parts(
    vm: &mut Vm,
    closure: u32,
    pat: u32,
    flags: u32,
) -> Option<(StringId, u16)> {
    let id = ObjectId::from_raw(closure)?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let chunk = crate::vm::upvalue::closure_chunk(header)?;
    if vm::is_stub(vm, chunk) && vm.gale_ready(chunk, Late::Instruction).is_err() {
        return None;
    }
    let pattern = {
        let body = vm.chunk_body(chunk).ok()?;
        body.consts.get(usize::from(pat as u16)).copied()?
    };
    let source = pattern.as_string()?;
    Some((source, flags as u16))
}
/// Allocates a RegExp object for `source` and `bits`.
fn regexp_literal_value(vm: &mut Vm, source: StringId, bits: u16) -> Value {
    let proto = vm.intrinsics.regexp_proto;
    let obj = alloc_regexp(
        vm,
        source,
        bits,
        crate::heap::CompiledHandle::default(),
        proto,
    );
    Value::from_object(obj)
}
/// Creates a RegExp literal from the constants of `closure`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_new_regexp(closure: u32, pat: u32, flags: u32) -> u64 {
    let vm = vm();
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return SENTINEL;
    };
    regexp_literal_value(vm, source, bits).to_bits()
}
/// Converts a string or non-symbol primitive to a `StringId` without invoking JS.
#[inline]
fn rx_input_string(vm: &mut Vm, val: Value) -> Option<StringId> {
    if let Some(sid) = val.as_string() {
        return Some(sid);
    }
    let rests = vm.heap.rests(true);
    let sid = if let Some(n) = val.as_i32() {
        let mut buf = [0u8; crate::builtins::number_ops::INT_DIGITS];
        let bytes = crate::builtins::number_ops::int_digits(n, 10, &mut buf);
        Some(vm.heap.strings.intern_ascii(bytes))
    } else if val.is_number() {
        let mut buf = ryu_js::Buffer::new();
        let bytes = buf.format(val.as_f64_unchecked()).as_bytes();
        Some(vm.heap.strings.intern_ascii(bytes))
    } else if val.is_undefined() {
        Some(vm.heap.strings.intern_ascii(b"undefined"))
    } else if val.is_null() {
        Some(vm.heap.strings.intern_ascii(b"null"))
    } else if let Some(b) = val.as_bool() {
        Some(
            vm.heap
                .strings
                .intern_ascii(if b { b"true" } else { b"false" }),
        )
    } else {
        None
    };
    vm.heap.rests(rests);
    sid
}
/// `rx.test(input)` shortcut for a plain RegExp, or -1 to fall back.
fn regexp_bool_shortcut(vm: &mut Vm, rx: Value, input: Value) -> i32 {
    if vm.fuel < 16 {
        return -1;
    }
    let Some(sid) = rx_input_string(vm, input) else {
        return -1;
    };
    let bits =
        crate::builtins::regexp::exec_or_test_shortcut(vm, rx, Value::from_string(sid), true, 0);
    if vm.pending_throw.is_some() {
        vm.pending_throw = None;
        return -1;
    }
    if bits == Value::EMPTY.to_bits() {
        return -1;
    }
    if bits == Value::TRUE.to_bits() || bits == Value::FALSE.to_bits() {
        *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
        return i32::from(bits == Value::TRUE.to_bits());
    }
    -1
}
/// Remembers that `rx` is a plain RegExp for the compiled reject cache.
fn remember_rx_test(vm: &mut Vm, rx: u64) {
    let Some(rx_id) = Value::from_bits(rx).as_object() else {
        return;
    };
    let at = (rx_id.raw() & 127) as usize;
    let word = vm.heap.get_word(rx_id.raw(), 0);
    let gc = vm.heap.gc_count() as u32;
    let epoch = vm.heap.shapes.global_proto_epoch();
    let e = rx_test_cache()[at];
    if e.obj_raw == rx_id.raw() && e.word == word && e.gc == gc && e.epoch == epoch {
        return;
    }
    let header = vm.heap.header(rx_id);
    let info = (header.kind == ObjectKind::RegExp)
        .then(|| {
            let data = header.regexp_data();
            let text = vm.heap.strings.ascii_bytes(data.source)?;
            let pat = core::str::from_utf8(text).ok()?;
            super::super::engine::anchored_start_reject(pat, data.flags_bits)
        })
        .flatten();
    let (min_len, first_lo, first_hi, kind) = match info {
        Some((min_len, first_lo, first_hi)) => (min_len, first_lo, first_hi, 0),
        None => (0, 0, 0, 1),
    };
    rx_test_cache()[at] = RxTestEntry {
        word,
        obj_raw: rx_id.raw(),
        gc,
        epoch,
        first_lo,
        first_hi,
        min_len,
        kind,
        _pad: [0; 4],
    };
}
/// `rx.test(input)` for a plain RegExp and a string or primitive, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_regexp_test(rx: u64, input: u64) -> i32 {
    let vm = vm();
    let result = regexp_bool_shortcut(vm, Value::from_bits(rx), Value::from_bits(input));
    if result >= 0 {
        remember_rx_test(vm, rx);
    }
    result
}
/// `rx.test(input)` for a RegExp literal and a string or primitive, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_regexp_test_lit(closure: u32, pat: u32, flags: u32, input: u64) -> i32 {
    let vm = vm();
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return -1;
    };
    if bits & (RegExpFlags::GLOBAL | RegExpFlags::STICKY) != 0 {
        return -1;
    }
    let Some(sid) = rx_input_string(vm, Value::from_bits(input)) else {
        return -1;
    };
    let result = crate::builtins::regexp::test_literal_direct(vm, source, bits, sid);
    if result.is_empty() {
        return -1;
    }
    *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
    i32::from(result == Value::TRUE)
}
/// The capture `cap` of a match array, `EMPTY` for no match.
fn capture_from_match(vm: &Vm, result: Value, cap: u32) -> u64 {
    if result.is_null() {
        return Value::EMPTY.to_bits();
    }
    let Some(array) = result.as_object() else {
        return SENTINEL;
    };
    let Some(elements) = vm.heap.elements_of(array) else {
        return Value::UNDEFINED.to_bits();
    };
    match vm.heap.elements.get_elem(elements, cap) {
        Some(value) if !value.is_empty() => value.to_bits(),
        _ => Value::UNDEFINED.to_bits(),
    }
}
/// `rx.exec(input)` for a plain RegExp and a string or primitive, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_regexp_exec(rx: u64, input: u64) -> u64 {
    let vm = vm();
    if vm.fuel < 16 {
        return SENTINEL;
    }
    let Some(sid) = rx_input_string(vm, Value::from_bits(input)) else {
        return SENTINEL;
    };
    let out = crate::builtins::regexp::exec_or_test_shortcut(
        vm,
        Value::from_bits(rx),
        Value::from_string(sid),
        false,
        0,
    );
    if vm.pending_throw.is_some() {
        vm.pending_throw = None;
        return SENTINEL;
    }
    if out == Value::EMPTY.to_bits() {
        SENTINEL
    } else {
        out
    }
}
/// `rx.exec(text)` for a stateless RegExp literal, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_regexp_exec_lit(this: u64, closure: u32, pat: u32, flags: u32) -> u64 {
    let vm = vm();
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return SENTINEL;
    };
    if bits & (RegExpFlags::GLOBAL | RegExpFlags::STICKY) != 0 {
        return SENTINEL;
    }
    let Some(sid) = rx_input_string(vm, Value::from_bits(this)) else {
        return SENTINEL;
    };
    if vm.fuel < 16 {
        return SENTINEL;
    }
    let direct = crate::builtins::regexp::exec_literal_direct(vm, source, bits, sid);
    if direct != Value::EMPTY.to_bits() {
        *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
        return direct;
    }
    let rx = regexp_literal_value(vm, source, bits);
    let out =
        crate::builtins::regexp::exec_or_test_shortcut(vm, rx, Value::from_string(sid), false, 0);
    if vm.pending_throw.is_some() {
        vm.pending_throw = None;
        return SENTINEL;
    }
    if out == Value::EMPTY.to_bits() {
        return SENTINEL;
    }
    *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
    out
}
/// `rx.exec(input)` for whether a plain RegExp matched, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_regexp_exec_bool(rx: u64, input: u64) -> i32 {
    let vm = vm();
    regexp_bool_shortcut(vm, Value::from_bits(rx), Value::from_bits(input))
}
/// `rx.exec(input)` for whether a RegExp literal matched, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_regexp_exec_bool_lit(input: u64, closure: u32, pat: u32, flags: u32) -> i32 {
    let vm = vm();
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return -1;
    };
    if bits & (RegExpFlags::GLOBAL | RegExpFlags::STICKY) != 0 {
        return -1;
    }
    let Some(sid) = rx_input_string(vm, Value::from_bits(input)) else {
        return -1;
    };
    let result = crate::builtins::regexp::test_literal_direct(vm, source, bits, sid);
    if result.is_empty() {
        return -1;
    }
    *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
    i32::from(result == Value::TRUE)
}
/// `rx.exec(input)` capture at `cap`, `Value::EMPTY` for no match, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_regexp_exec_cap(rx: u64, input: u64, cap: u32) -> u64 {
    let vm = vm();
    if vm.fuel < 16 {
        return SENTINEL;
    }
    let Some(sid) = rx_input_string(vm, Value::from_bits(input)) else {
        return SENTINEL;
    };
    let out = crate::builtins::regexp::exec_or_test_shortcut(
        vm,
        Value::from_bits(rx),
        Value::from_string(sid),
        false,
        0,
    );
    if vm.pending_throw.is_some() {
        vm.pending_throw = None;
        return SENTINEL;
    }
    if out == Value::EMPTY.to_bits() {
        return SENTINEL;
    }
    capture_from_match(vm, Value::from_bits(out), cap)
}
/// Whether the stock `RegExp` split protocol and species getter are intact.
fn split_rx_protocol_clean(vm: &mut Vm) -> bool {
    use crate::heap::RegExpProtocol;
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let verdict = crate::builtins::regexp::regexp_protocol(vm);
    if !verdict.has(RegExpProtocol::EXEC) || !verdict.has(RegExpProtocol::SPLIT) {
        return false;
    }
    let Some(entry) = crate::builtins::object::own_entry(vm, proto, Atom::CONSTRUCTOR) else {
        return false;
    };
    let Some(ctor) = (!entry.flags.is_accessor())
        .then(|| entry.value.as_object())
        .flatten()
    else {
        return false;
    };
    let species = Atom::from_symbol(crate::builtins::symbol::SYMBOL_SPECIES);
    crate::builtins::object::own_entry(vm, ctor, species).is_some_and(|e| {
        e.flags.is_accessor() && crate::builtins::array::is_default_species_getter(vm, e.value)
    })
}
/// Splits flat Latin-1 `input` on runs of `byte`, or `None` to fall back.
fn split_on_rx_byte(vm: &mut Vm, input: StringId, byte: u8) -> Option<u64> {
    let len = match vm.heap.strings.text(input) {
        Some(crate::string::Text::Latin1(hay)) => hay.len(),
        _ => return None,
    };
    if vm.fuel != u64::MAX && vm.charge_work(len as u64).is_err() {
        return Some(SENTINEL);
    }
    enum Scan {
        Whole,
        Ranges(smallvec::SmallVec<[(u32, u32); 16]>),
    }
    let scan = {
        let Some(crate::string::Text::Latin1(hay)) = vm.heap.strings.text(input) else {
            return None;
        };
        match crate::builtins::string_ops::find_byte(hay, byte) {
            None => Scan::Whole,
            Some(first) => {
                let mut ranges: smallvec::SmallVec<[(u32, u32); 16]> = smallvec::SmallVec::new();
                let mut at = first;
                loop {
                    let start = at;
                    while at < hay.len() && hay[at] == byte {
                        at += 1;
                    }
                    ranges.push((start as u32, at as u32));
                    if at >= hay.len() {
                        break;
                    }
                    let Some(rel) = crate::builtins::string_ops::find_byte(&hay[at..], byte) else {
                        break;
                    };
                    at += rel;
                }
                Scan::Ranges(ranges)
            }
        }
    };
    let ranges = match scan {
        Scan::Whole => {
            return Some(super::pure::new_array(vm, vec![Value::from_string(input)]));
        }
        Scan::Ranges(ranges) => ranges,
    };
    if let Some(&(s, e)) = ranges.last() {
        crate::builtins::regexp::record_rx_match_only(vm, input, s, e);
    }
    let mut parts = Vec::with_capacity(ranges.len() + 1);
    let mut from = 0u32;
    for (start, end) in ranges {
        parts.push(split_piece(vm, input, from, start));
        from = end;
    }
    parts.push(split_piece(vm, input, from, len as u32));
    Some(super::pure::new_array(vm, parts))
}
/// `text.split(sep)` for a string or plain RegExp, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_split_rx(this: u64, sep: u64) -> u64 {
    if Value::from_bits(sep).as_string().is_some() {
        return h_str_split(this, sep);
    }
    let vm = vm();
    if let Some(input) = Value::from_bits(this).as_string()
        && let Some(rx_id) = Value::from_bits(sep).as_object()
        && split_rx_protocol_clean(vm)
    {
        let h = vm.heap.header(rx_id);
        if h.kind == ObjectKind::RegExp
            && h.proto == vm.intrinsics.regexp_proto
            && h.shape != ShapeId::DICT
            && h.shape != ShapeId::PROXY
        {
            let data = h.regexp_data();
            let byte = vm
                .heap
                .strings
                .ascii_bytes(data.source)
                .and_then(|b| core::str::from_utf8(b).ok())
                .and_then(|p| super::super::engine::single_byte_plus_class(p, data.flags_bits));
            if let Some(byte) = byte
                && let Some(result) = split_on_rx_byte(vm, input, byte)
            {
                return result;
            }
        }
    }
    let result = crate::builtins::regexp::split_text(
        vm,
        Value::from_bits(sep),
        Value::from_bits(this),
        Value::UNDEFINED,
    );
    match result {
        Some(Ok(val)) => val.to_bits(),
        _ => SENTINEL,
    }
}
/// `text.split(rx)` for a RegExp literal, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_split_rx_lit(this: u64, closure: u32, pat: u32, flags: u32) -> u64 {
    let vm = vm();
    let Some(input) = Value::from_bits(this).as_string() else {
        return SENTINEL;
    };
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return SENTINEL;
    };
    if bits & RegExpFlags::STICKY != 0 {
        return SENTINEL;
    }
    if split_rx_protocol_clean(vm) {
        let byte = vm
            .heap
            .strings
            .ascii_bytes(source)
            .and_then(|b| core::str::from_utf8(b).ok())
            .and_then(|p| super::super::engine::single_byte_plus_class(p, bits));
        if let Some(byte) = byte
            && let Some(result) = split_on_rx_byte(vm, input, byte)
        {
            return result;
        }
    }
    let rx = regexp_literal_value(vm, source, bits);
    let result =
        crate::builtins::regexp::split_text(vm, rx, Value::from_string(input), Value::UNDEFINED);
    match result {
        Some(Ok(val)) => val.to_bits(),
        _ => SENTINEL,
    }
}
/// `text.replace(pat, repl)` for a string or plain RegExp and a string, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_replace_rx(this: u64, pat: u64, repl: u64) -> u64 {
    if Value::from_bits(pat).as_string().is_some() {
        return h_str_replace(this, pat, repl);
    }
    if Value::from_bits(repl).as_string().is_none() {
        return SENTINEL;
    }
    let vm = vm();
    let result = crate::builtins::regexp::replace_text(
        vm,
        &mut crate::DefaultHost,
        Value::from_bits(pat),
        [Value::from_bits(this), Value::from_bits(repl)],
        false,
    );
    match result {
        Some(Ok(val)) => val.to_bits(),
        _ => SENTINEL,
    }
}
/// `text.replace(rx, repl)` for a RegExp literal and string replacement, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_replace_rx_lit(
    this: u64,
    closure: u32,
    pat: u32,
    flags: u32,
    repl: u64,
) -> u64 {
    let vm = vm();
    let (Some(input), Some(repl_id)) = (
        Value::from_bits(this).as_string(),
        Value::from_bits(repl).as_string(),
    ) else {
        return SENTINEL;
    };
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return SENTINEL;
    };
    if bits & RegExpFlags::STICKY != 0 {
        return SENTINEL;
    }
    let direct = crate::builtins::regexp::replace_literal_direct(vm, source, bits, input, repl_id);
    if !direct.is_empty() {
        return direct.to_bits();
    }
    let rx = regexp_literal_value(vm, source, bits);
    let result = crate::builtins::regexp::replace_text(
        vm,
        host(),
        rx,
        [Value::from_string(input), Value::from_bits(repl)],
        false,
    );
    match result {
        Some(Ok(val)) => {
            *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
            val.to_bits()
        }
        _ => SENTINEL,
    }
}
/// `REGEXP_REPLACE_LIT` with a string replacement: checks `callee` is `String.prototype.replace`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_replace_rx_lit_op(
    callee: u64,
    this: u64,
    closure: u32,
    pat: u32,
    flags: u32,
    repl: u64,
) -> u64 {
    if !crate::vm::call::is_string_replace(vm(), Value::from_bits(callee)) {
        return SENTINEL;
    }
    h_str_replace_rx_lit(this, closure, pat, flags, repl)
}
/// `REGEXP_REPLACE_LIT` with a callable replacement from call window `at`; `EMPTY` falls back.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_replace_rx_lit_fn(at: u32, closure: u32, pat: u32, flags: u32) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    let at = at as usize;
    let (callee, this, repl) = (vm.regs[at], vm.regs[at + 1], vm.regs[at + 3]);
    if !crate::vm::call::is_string_replace(vm, callee) {
        return Value::EMPTY.to_bits();
    }
    let Some(input) = this.as_string() else {
        return Value::EMPTY.to_bits();
    };
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return Value::EMPTY.to_bits();
    };
    if bits & RegExpFlags::STICKY != 0 {
        return Value::EMPTY.to_bits();
    }
    if let Some(repl_id) = repl.as_string() {
        let direct =
            crate::builtins::regexp::replace_literal_direct(vm, source, bits, input, repl_id);
        if !direct.is_empty() {
            return direct.to_bits();
        }
    } else if !crate::builtins::proxy::is_callable_value(vm, repl) {
        return Value::EMPTY.to_bits();
    } else if crate::builtins::regexp::replace_literal_miss_direct(vm, source, bits, input) {
        return this.to_bits();
    }
    let rx = regexp_literal_value(vm, source, bits);
    match crate::builtins::regexp::replace_text(vm, host, rx, [this, repl], false) {
        Some(Ok(val)) => {
            *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
            val.to_bits()
        }
        Some(Err(err)) => native_result(Err(err)),
        None => Value::EMPTY.to_bits(),
    }
}
/// Runs `text.replace(pat, repl)` for a plain RegExp and string or callable replacement, reading
/// the receiver and arguments at call window `at`; `EMPTY` falls back and `SENTINEL` threw.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_replace_rx_fn(at: u32) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    let at = at as usize;
    let (this, pat, repl) = (vm.regs[at + 1], vm.regs[at + 2], vm.regs[at + 3]);
    match crate::builtins::regexp::replace_text(vm, host, pat, [this, repl], false) {
        Some(Ok(val)) => val.to_bits(),
        Some(Err(err)) => native_result(Err(err)),
        None => Value::EMPTY.to_bits(),
    }
}
/// `text.match(rx)` for a plain RegExp with the built-in `@@match`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_match(this: u64, rx: u64) -> u64 {
    let vm = vm();
    let result = crate::builtins::regexp::match_text(
        vm,
        host(),
        Value::from_bits(rx),
        Value::from_bits(this),
    );
    match result {
        Some(Ok(val)) => val.to_bits(),
        _ => SENTINEL,
    }
}
/// `text.match(rx)` for a stateless RegExp literal, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_match_lit(this: u64, closure: u32, pat: u32, flags: u32) -> u64 {
    let vm = vm();
    let Some(sid) = Value::from_bits(this).as_string() else {
        return SENTINEL;
    };
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return SENTINEL;
    };
    if bits & RegExpFlags::STICKY != 0 {
        return SENTINEL;
    }
    let rx = regexp_literal_value(vm, source, bits);
    let result = crate::builtins::regexp::match_text(vm, host(), rx, Value::from_string(sid));
    match result {
        Some(Ok(val)) => {
            *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
            val.to_bits()
        }
        _ => SENTINEL,
    }
}
/// `text.match(rx)` capture `cap` for a stateless literal, `EMPTY` for no match, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_match_cap_lit(
    this: u64,
    closure: u32,
    pat: u32,
    flags: u32,
    cap: u32,
) -> u64 {
    let vm = vm();
    let Some(sid) = Value::from_bits(this).as_string() else {
        return SENTINEL;
    };
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return SENTINEL;
    };
    if bits & (RegExpFlags::GLOBAL | RegExpFlags::STICKY) != 0 {
        return SENTINEL;
    }
    let rx = regexp_literal_value(vm, source, bits);
    let Some(Ok(val)) =
        crate::builtins::regexp::match_text(vm, host(), rx, Value::from_string(sid))
    else {
        return SENTINEL;
    };
    *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
    capture_from_match(vm, val, cap)
}
/// `text.search(rx)` for a plain RegExp with the built-in `@@search`, else -2.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_search(this: u64, rx: u64) -> i32 {
    let vm = vm();
    let result =
        crate::builtins::regexp::search_text(vm, Value::from_bits(rx), Value::from_bits(this));
    match result {
        Some(Ok(val)) => val.as_i32().unwrap_or(-2),
        _ => -2,
    }
}
/// `text.search(rx)` for a stateless RegExp literal, else -2.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_search_lit(this: u64, closure: u32, pat: u32, flags: u32) -> i32 {
    let vm = vm();
    let Some(sid) = Value::from_bits(this).as_string() else {
        return -2;
    };
    let Some((source, bits)) = regexp_literal_parts(vm, closure, pat, flags) else {
        return -2;
    };
    if bits & (RegExpFlags::GLOBAL | RegExpFlags::STICKY) != 0 {
        return -2;
    }
    let rx = regexp_literal_value(vm, source, bits);
    let result = crate::builtins::regexp::search_text(vm, rx, Value::from_string(sid));
    match result {
        Some(Ok(val)) => {
            *super::regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
            val.as_i32().unwrap_or(-2)
        }
        _ => -2,
    }
}
/// Starts an array iterator of `kind` (0 keys, 1 values, 2 entries), else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_iter(this: u64, kind: i32) -> u64 {
    let vm = vm();
    match crate::builtins::array::create_array_iterator(vm, host(), Value::from_bits(this), kind) {
        Ok(val) => val.to_bits(),
        Err(_) => SENTINEL,
    }
}
/// Builds the `{ value, done }` result of an iterator step.
#[inline]
fn iter_result_bits(vm: &mut Vm, value: Value, done: bool) -> u64 {
    crate::vm::make_iter_result(vm, value, done).map_or(SENTINEL, Value::to_bits)
}
/// Builds an iterator result `{ value, done }` object for `RETURN_ITER_RESULT`.
#[unsafe(no_mangle)]
pub extern "C" fn h_iter_result(value: u64, done: u64) -> u64 {
    crate::vm::iter::make_iter_result_raw(vm(), Value::from_bits(value), Value::from_bits(done))
        .to_bits()
}
/// Advances an array iterator, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_iter_next(this: u64) -> u64 {
    match crate::builtins::array::array_iter_next_direct(vm(), Value::from_bits(this)) {
        Some(val) => val.to_bits(),
        None => SENTINEL,
    }
}
/// `this.slice(start, end)` when that runs nothing of the page, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_slice(this: u64, start: i32, end: i32, argc: i32) -> u64 {
    let (start_arg, end_arg) = match argc {
        0 => (Value::UNDEFINED, Value::UNDEFINED),
        1 => (Value::from_i32(start), Value::UNDEFINED),
        _ => (Value::from_i32(start), Value::from_i32(end)),
    };
    let out = crate::builtins::array::concat::slice_fast(
        vm(),
        Value::from_bits(this),
        start_arg,
        end_arg,
    );
    if out.is_empty() {
        SENTINEL
    } else {
        out.to_bits()
    }
}
/// Index of `want` in `data` from `start`, or -1.
fn index_of_i32(data: &[i32], want: Value, start: usize) -> i32 {
    let Some(w) = want.as_i32().or_else(|| {
        let f = want.as_f64()?;
        (f.fract() == 0.0 && f >= i32::MIN as f64 && f <= i32::MAX as f64).then_some(f as i32)
    }) else {
        return -1;
    };
    data.get(start..)
        .and_then(|slice| slice.iter().position(|&x| x == w))
        .map_or(-1, |i| (start + i) as i32)
}
/// Index of `f` in `data` from `start`, or -1.
fn index_of_f64(data: &[f64], f: f64, start: usize, includes: bool) -> i32 {
    let Some(slice) = data.get(start..) else {
        return -1;
    };
    if f.is_nan() {
        if !includes {
            return -1;
        }
        return slice
            .iter()
            .position(|x| x.is_nan())
            .map_or(-1, |i| (start + i) as i32);
    }
    slice
        .iter()
        .position(|&x| x == f)
        .map_or(-1, |i| (start + i) as i32)
}
/// Whether string `sid` is the Latin-1 text `want`, or `None` for a rope.
fn string_equals_latin1(vm: &Vm, sid: StringId, want: &[u8]) -> Option<bool> {
    Some(match vm.heap.strings.text(sid)? {
        crate::string::Text::Latin1(bytes) => bytes == want,
        crate::string::Text::Utf16(units) => {
            units.len() == want.len() && units.iter().zip(want).all(|(&a, &b)| a == u16::from(b))
        }
        crate::string::Text::Wide(wide) => wide.len() == want.len() && wide.eq_latin1(0, want),
    })
}
/// Index of string `want` in `slice` from `start`, or -2 for the page.
fn index_of_string(vm: &Vm, slice: &[Value], want: StringId, start: usize) -> i32 {
    let Some(crate::string::Text::Latin1(want_bytes)) = vm.heap.strings.text(want) else {
        return -2;
    };
    let want_bits = Value::from_string(want).to_bits();
    for (off, &v) in slice.iter().enumerate() {
        let idx = start + off;
        if v.is_empty() {
            return -2;
        }
        if v.to_bits() == want_bits {
            return idx as i32;
        }
        if let Some(sid) = v.as_string() {
            match string_equals_latin1(vm, sid, want_bytes) {
                Some(true) => return idx as i32,
                Some(false) => {}
                None => return -2,
            }
        }
    }
    -1
}
/// Index of `target` in `slice` from `start`, or -2 when the page must answer.
fn index_of_values(
    vm: &Vm,
    slice: &[Value],
    target: Value,
    needle: u64,
    start: usize,
    includes: bool,
) -> i32 {
    if let Some(want) = target.as_string() {
        return index_of_string(vm, slice, want, start);
    }
    let target_f = target.as_f64();
    let target_nan = target_f.is_some_and(f64::is_nan);
    let target_big = target.is_bigint();
    for (off, &v) in slice.iter().enumerate() {
        let idx = start + off;
        if v.is_empty() {
            return -2;
        }
        if target_nan {
            if includes && v.as_f64().is_some_and(f64::is_nan) {
                return idx as i32;
            }
            continue;
        }
        if v.to_bits() == needle {
            return idx as i32;
        }
        if let (Some(a), Some(b)) = (v.as_f64(), target_f) {
            if a == b {
                return idx as i32;
            }
            continue;
        }
        if target_big && v.is_bigint() {
            return -2;
        }
    }
    -1
}
/// `Array.prototype.indexOf` (0) or `includes` (1) on a dense array, else -2.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_index_of(arr: u64, needle: u64, from: i32, is_includes: i32) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(arr).as_object() else {
        return -2;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return -2;
    }
    let Some(el_id) = header.elements else {
        return -1;
    };
    let len = match vm.heap.elements.get(el_id) {
        Some(ElementsKind::Sparse(_)) | None => return -2,
        Some(kind) => kind.len(),
    };
    if len == 0 {
        return -1;
    }
    let start = if from < 0 {
        (i64::from(len) + i64::from(from)).max(0) as usize
    } else {
        from as usize
    };
    if start >= len as usize {
        return -1;
    }
    let work = u64::from(len - start as u32);
    if vm.fuel != u64::MAX && vm.charge_work(work).is_err() {
        return -2;
    }
    let Some(kind) = vm.heap.elements.get(el_id) else {
        return -2;
    };
    let target = Value::from_bits(needle);
    let includes = is_includes != 0;
    match kind {
        ElementsKind::Empty => -1,
        ElementsKind::PackedI32(data) => index_of_i32(data, target, start),
        ElementsKind::InlineI32 { len, data } => {
            index_of_i32(ElementsKind::inline_i32_slice(*len, data), target, start)
        }
        ElementsKind::PackedF64(data) => {
            let Some(f) = target.as_f64() else {
                return -1;
            };
            index_of_f64(data, f, start, includes)
        }
        ElementsKind::PackedValues(data) => index_of_values(
            vm,
            data.get(start..).unwrap_or(&[]),
            target,
            needle,
            start,
            includes,
        ),
        ElementsKind::InlineValue(value) => {
            if value.is_empty() {
                -2
            } else {
                index_of_values(
                    vm,
                    core::slice::from_ref(value),
                    target,
                    needle,
                    start,
                    includes,
                )
            }
        }
        ElementsKind::Sparse(_) => -2,
    }
}
/// `encodeURIComponent` (0), `encodeURI` (1), `decodeURIComponent` (2) or `decodeURI` (3).
#[unsafe(no_mangle)]
pub extern "C" fn h_uri_op(input: u64, mode: i32) -> u64 {
    let vm = vm();
    let Some(sid) = Value::from_bits(input).as_string() else {
        return SENTINEL;
    };
    use crate::builtins::uri;
    let result = match mode {
        0 => uri::encode_uri_component_id(&mut vm.heap, sid),
        1 => uri::encode_uri_id(&mut vm.heap, sid),
        2 => uri::decode_uri_component_id(&mut vm.heap, sid),
        _ => uri::decode_uri_id(&mut vm.heap, sid),
    };
    match result {
        Ok(out) => Value::from_string(out).to_bits(),
        Err(_) => SENTINEL,
    }
}
/// `text.trim()` (0), `trimStart()` (1) or `trimEnd()` (2), else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_trim(this: u64, mode: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(this).as_string() else {
        return SENTINEL;
    };
    if let Some(crate::string::Text::Latin1(bytes)) = vm.heap.strings.text(id) {
        let head = mode != 2;
        let tail = mode != 1;
        let is_ws = |b: u8| matches!(b, 0x09..=0x0D | 0x20 | 0xA0);
        let (mut start, mut end) = (0usize, bytes.len());
        while head && start < end && is_ws(bytes[start]) {
            start += 1;
        }
        while tail && end > start && is_ws(bytes[end - 1]) {
            end -= 1;
        }
        if start == 0 && end == bytes.len() {
            return this;
        }
        let piece = vm
            .heap
            .strings
            .slice(id, start as u32, (end - start) as u32);
        return Value::from_string(piece).to_bits();
    }
    // Ropes and UTF-16 go through the general kernel, which may flatten and allocate.
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(vm.heap.strings.len(id))).is_err() {
        return SENTINEL;
    }
    let piece = match mode {
        1 => crate::builtins::string_ops::trim_start(&mut vm.heap, id),
        2 => crate::builtins::string_ops::trim_end(&mut vm.heap, id),
        _ => crate::builtins::string_ops::trim(&mut vm.heap, id),
    };
    Value::from_string(piece).to_bits()
}
/// `text.lastIndexOf(pat, from)`, or -1 when not found and -2 for the interpreter.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_last_index_of(this: u64, pat: u64, from: i32, has_from: i32) -> i32 {
    let vm = vm();
    let (Some(id), Some(search)) = (
        Value::from_bits(this).as_string(),
        Value::from_bits(pat).as_string(),
    ) else {
        return -2;
    };
    let fast = match (vm.heap.strings.text(id), vm.heap.strings.text(search)) {
        (Some(crate::string::Text::Latin1(hay)), Some(crate::string::Text::Latin1(needle))) => {
            let pos = if has_from == 0 {
                hay.len()
            } else {
                (from.max(0) as usize).min(hay.len())
            };
            let (found, work) = if needle.is_empty() {
                (Some(pos), 0)
            } else if needle.len() > hay.len() {
                (None, hay.len() as u64)
            } else {
                let end = pos.saturating_add(needle.len()).min(hay.len());
                let at = if needle.len() == 1 {
                    crate::builtins::string_ops::rfind_byte(&hay[..end], needle[0])
                } else {
                    crate::builtins::string_ops::rfind_bytes(&hay[..end], needle)
                };
                (at, end as u64)
            };
            Some((found, work))
        }
        _ => None,
    };
    if let Some((found, work)) = fast {
        if vm.fuel != u64::MAX && vm.charge_work(work).is_err() {
            return -2;
        }
        return found.map_or(-1, |i| i as i32);
    }
    // Ropes and UTF-16 go through the general kernel, which may flatten and allocate.
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(vm.heap.strings.len(id))).is_err() {
        return -2;
    }
    let pos = if has_from == 0 {
        i64::MAX
    } else {
        i64::from(from)
    };
    match crate::builtins::string_ops::last_index_of(&mut vm.heap, id, search, pos) {
        Some(i) => i as i32,
        None => -1,
    }
}
/// Collection iterator tags from `builtins::collections::weak`, which are module-private there.
const MAP_ITER_KEYS: u32 = 0x4b53_6301;
const MAP_ITER_VALUES: u32 = 0x4b53_6302;
const MAP_ITER_ENTRIES: u32 = 0x4b53_6303;
const SET_ITER_VALUES: u32 = 0x4b53_6304;
const SET_ITER_ENTRIES: u32 = 0x4b53_6305;
/// Inline slots of a collection iterator, as `create_iterator` fills them.
const COLL_ITER_TARGET: u8 = 0;
const COLL_ITER_POSITION: u8 = 1;
/// Advances a built-in Map or Set iterator without `collection_step`'s result boxes.
fn coll_iter_next_fast(vm: &mut Vm, value: Value, is_map: bool) -> Option<u64> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    let kind = header.aux_u32;
    let (first, last) = if is_map {
        (MAP_ITER_KEYS, MAP_ITER_ENTRIES)
    } else {
        (SET_ITER_VALUES, SET_ITER_ENTRIES)
    };
    if header.kind != ObjectKind::Ordinary || !(first..=last).contains(&kind) {
        return None;
    }
    let position = vm.heap.inline_value(id, COLL_ITER_POSITION);
    let mut cursor = match position.as_i32() {
        Some(int) if int >= 0 => int as u64,
        Some(_) => return Some(iter_result_bits(vm, Value::UNDEFINED, true)),
        None => match position.as_f64() {
            Some(number) if number >= 0.0 => number as u64,
            _ => return Some(iter_result_bits(vm, Value::UNDEFINED, true)),
        },
    };
    let target = vm.heap.inline_value(id, COLL_ITER_TARGET).as_object()?;
    let (_, payload) = vm.heap.kind_payload_of(target);
    let item = if is_map {
        let next = keyed::next_entry::<(Value, Value)>(vm, payload, &mut cursor);
        next.map(|(key, value)| match kind {
            MAP_ITER_KEYS => key,
            MAP_ITER_VALUES => value,
            _ => crate::vm::array_from_values(vm, &[key, value]),
        })
    } else {
        let next = keyed::next_entry::<Value>(vm, payload, &mut cursor);
        next.map(|value| {
            if kind == SET_ITER_VALUES {
                value
            } else {
                crate::vm::array_from_values(vm, &[value, value])
            }
        })
    };
    let position = match item {
        Some(_) if cursor <= u32::MAX as u64 => Value::from_u32(cursor as u32),
        Some(_) => Value::from_number(cursor as f64),
        None => Value::UNDEFINED,
    };
    vm.heap
        .set_inline_primitive(id, COLL_ITER_POSITION, position);
    Some(iter_result_bits(
        vm,
        item.unwrap_or(Value::UNDEFINED),
        item.is_none(),
    ))
}
/// Advances a Map iterator (1) or Set iterator (0), else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_coll_iter_next(this: u64, is_map: i32) -> u64 {
    let vm = vm();
    let value = Value::from_bits(this);
    if let Some(bits) = coll_iter_next_fast(vm, value, is_map != 0) {
        return bits;
    }
    let result = if is_map != 0 {
        crate::builtins::collections::map_iterator_step(vm, value)
    } else {
        crate::builtins::collections::set_iterator_step(vm, value)
    };
    match result {
        Ok(item) => iter_result_bits(vm, item.unwrap_or(Value::UNDEFINED), item.is_none()),
        Err(_) => SENTINEL,
    }
}
/// `Object.prototype.toString` for common values, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_obj_to_string(this: u64) -> u64 {
    let out = crate::vm::call::object_to_string(vm(), Value::from_bits(this));
    if out.is_empty() {
        SENTINEL
    } else {
        out.to_bits()
    }
}
/// `Array.prototype.join` for a short dense array, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_join(this: u64, sep: u64) -> u64 {
    let joined = crate::builtins::array::join::join_plain(
        vm(),
        Value::from_bits(this),
        Value::from_bits(sep),
    );
    if joined.is_empty() {
        SENTINEL
    } else {
        joined.to_bits()
    }
}
const NO_SYM_CACHE_LEN: usize = 128;
struct NoSymCache {
    /// Pointer to the call table of the current link, which differs after every link.
    token: usize,
    shapes: [(u32, u32); NO_SYM_CACHE_LEN],
}
/// No-symbol shapes of the current link, by shape id and GC count.
static mut NO_SYM_CACHE: NoSymCache = NoSymCache {
    token: 0,
    shapes: [(0, 0); NO_SYM_CACHE_LEN],
};
#[inline(always)]
#[allow(static_mut_refs)]
fn no_sym_cache() -> &'static mut NoSymCache {
    unsafe { &mut NO_SYM_CACHE }
}
/// Whether dynamic `shape` holds no own symbols, remembering the answer for this link.
#[inline]
fn shape_has_no_symbols_cached(vm: &mut Vm, shape: ShapeId) -> bool {
    let cache = no_sym_cache();
    let token = rt().calls.as_ptr() as usize;
    if cache.token != token {
        cache.token = token;
        cache.shapes.fill((0, 0));
    }
    let gc = vm.heap.gc_count() as u32;
    let slot = ((shape.0.wrapping_mul(0x9E37_79B1) >> 25) as usize) & (NO_SYM_CACHE_LEN - 1);
    if cache.shapes[slot] == (shape.0, gc) {
        return true;
    }
    if !shape_has_no_symbols(vm, shape) {
        return false;
    }
    cache.shapes[slot] = (shape.0, gc);
    true
}
/// Whether dynamic `shape` holds no own symbol atoms.
fn shape_has_no_symbols(vm: &Vm, shape: ShapeId) -> bool {
    let mut cursor = shape;
    while cursor.is_dynamic() {
        let Some(node) = vm.heap.shapes.shape(cursor) else {
            return false;
        };
        if node.last_atom().is_symbol() {
            return false;
        }
        cursor = node.parent().unwrap_or(ShapeId::EMPTY);
    }
    true
}
/// `Object.getOwnPropertySymbols` for a shaped object with no symbols, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_own_symbols(obj: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return SENTINEL;
    };
    if vm.global_object == Some(id) {
        return SENTINEL;
    }
    let header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_EXOTIC != 0 {
        return SENTINEL;
    }
    if !matches!(header.kind, ObjectKind::Ordinary | ObjectKind::Array) {
        return SENTINEL;
    }
    let shape = header.shape;
    if shape != ShapeId::EMPTY
        && shape != ShapeId::DENSE_ARRAY
        && !(shape.is_dynamic() && shape_has_no_symbols_cached(vm, shape))
    {
        return SENTINEL;
    }
    super::pure::new_array(vm, Vec::new())
}
/// `Number.prototype.toString(radix)` for an i32 or a base-10 number, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_num_to_string(this: u64, radix: i32) -> u64 {
    if !(2..=36).contains(&radix) {
        return SENTINEL;
    }
    let vm = vm();
    let val = Value::from_bits(this);
    let rests = vm.heap.rests(true);
    let sid = if let Some(n) = val.as_i32() {
        let mut buf = [0u8; crate::builtins::number_ops::INT_DIGITS];
        let bytes = crate::builtins::number_ops::int_digits(n, radix as u32, &mut buf);
        Some(vm.heap.strings.intern_ascii(bytes))
    } else if val.is_number() && radix == 10 {
        let mut buf = ryu_js::Buffer::new();
        let bytes = buf.format(val.as_f64_unchecked()).as_bytes();
        Some(vm.heap.strings.intern_ascii(bytes))
    } else {
        None
    };
    vm.heap.rests(rests);
    match sid {
        Some(sid) => Value::from_string(sid).to_bits(),
        None => SENTINEL,
    }
}
/// `Object.values` (1) or `Object.entries` (2) for a shaped object, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_obj_collect(obj: u64, mode: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return SENTINEL;
    };
    if vm.global_object == Some(id) {
        return SENTINEL;
    }
    let header = vm.heap.header(id);
    let has_elements = header
        .elements
        .and_then(|raw| vm.heap.elements.get(raw))
        .is_some_and(|elements| !elements.is_empty());
    if !header.kind.is_ordinary_like() || has_elements {
        return SENTINEL;
    }
    if header.shape == ShapeId::EMPTY {
        return super::pure::new_array(vm, Vec::new());
    }
    let Some(keys) = crate::vm::name_lists::own_shape_keys(vm, header.shape) else {
        return SENTINEL;
    };
    let mut out = Vec::with_capacity(keys.len());
    for key in keys.iter() {
        let value = vm::read_own_slot(vm, id, header, key.offset);
        let item = if mode == 1 {
            value
        } else {
            let name = crate::vm::atom_key_value(vm, key.atom);
            if mode == 0 {
                name
            } else {
                crate::vm::array_from_values(vm, &[name, value])
            }
        };
        out.push(item);
    }
    super::pure::new_array(vm, out)
}
/// `parseFloat` for a string or number, `NaN` for nullish and bools, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_parse_float(val: u64) -> u64 {
    let v = Value::from_bits(val);
    if v.is_i32() {
        return val;
    }
    if let Some(n) = v.as_f64() {
        return Value::from_number(n + 0.0).to_bits();
    }
    let Some(id) = v.as_string() else {
        return __slow_h_parse_float(val);
    };
    let raw = id.0;
    if (u32::from(b'0') + 1..=u32::from(b'9') + 1).contains(&raw) {
        let digit = (raw - 1 - u32::from(b'0')) as i32;
        return Value::from_i32(digit).to_bits();
    }
    let vm = vm();
    let Some(data) = vm.heap.strings.get(id) else {
        return __slow_h_parse_float(val);
    };
    let bytes = match data {
        crate::string::JsStringData::AsciiShort { .. }
        | crate::string::JsStringData::AsciiLong { .. } => data.ascii_bytes().unwrap_or(&[]),
        crate::string::JsStringData::Latin1 { bytes, .. } => &bytes[..],
        _ => return __slow_h_parse_float(val),
    };
    let mut acc = 0i32;
    let mut count = 0usize;
    while count < bytes.len() && count < 9 && bytes[count].is_ascii_digit() {
        acc = acc * 10 + i32::from(bytes[count] - b'0');
        count += 1;
    }
    let next = bytes.get(count).copied();
    let too_long = count == 9 && next.is_some_and(|b| b.is_ascii_digit());
    if count != 0 && !too_long && !matches!(next, Some(b'.' | b'e' | b'E')) {
        return Value::from_i32(acc).to_bits();
    }
    __slow_h_parse_float(val)
}
/// `parseFloat` when the flat digit fast path does not apply.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_parse_float(val: u64) -> u64 {
    let vm = vm();
    let v = Value::from_bits(val);
    if let Some(id) = v.as_string() {
        let n = vm
            .heap
            .strings
            .with_text(id, crate::builtins::number_ops::parse_float);
        return Value::from_number(n).to_bits();
    }
    if let Some(n) = v.as_f64() {
        return Value::from_number(n + 0.0).to_bits();
    }
    if v.is_undefined() || v.is_null() || v.is_bool() {
        return Value::from_number(f64::NAN).to_bits();
    }
    SENTINEL
}
/// `parseInt` for a string or decimal whole number, `NaN` for nullish/bool, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_parse_int(val: u64, radix: i32) -> u64 {
    let v = Value::from_bits(val);
    if radix == 0 || radix == 10 {
        if v.is_i32() {
            return val;
        }
        if let Some(id) = v.as_string() {
            let raw = id.0;
            if (u32::from(b'0') + 1..=u32::from(b'9') + 1).contains(&raw) {
                let digit = (raw - 1 - u32::from(b'0')) as i32;
                return Value::from_i32(digit).to_bits();
            }
            let vm = vm();
            let Some(data) = vm.heap.strings.get(id) else {
                return __slow_h_parse_int(val, radix);
            };
            let bytes = match data {
                crate::string::JsStringData::AsciiShort { .. }
                | crate::string::JsStringData::AsciiLong { .. } => {
                    data.ascii_bytes().unwrap_or(&[])
                }
                crate::string::JsStringData::Latin1 { bytes, .. } => &bytes[..],
                _ => return __slow_h_parse_int(val, radix),
            };
            let hex = radix == 0
                && bytes.len() >= 2
                && bytes[0] == b'0'
                && matches!(bytes[1], b'x' | b'X');
            if !hex {
                let mut acc = 0i32;
                let mut count = 0usize;
                while count < bytes.len() && count < 9 && bytes[count].is_ascii_digit() {
                    acc = acc * 10 + i32::from(bytes[count] - b'0');
                    count += 1;
                }
                let too_long = count == 9 && bytes.get(count).is_some_and(|b| b.is_ascii_digit());
                if count != 0 && !too_long {
                    return Value::from_i32(acc).to_bits();
                }
            }
        }
    }
    __slow_h_parse_int(val, radix)
}
/// `parseInt` when the flat digit fast path does not apply.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_parse_int(val: u64, radix: i32) -> u64 {
    let vm = vm();
    let v = Value::from_bits(val);
    if let Some(id) = v.as_string() {
        let n = vm
            .heap
            .strings
            .with_text(id, |s| crate::builtins::number_ops::parse_int(s, radix));
        return Value::from_number(n).to_bits();
    }
    if (radix == 0 || radix == 10)
        && let Some(n) = v.as_f64()
        && (v.is_i32() || (1e-6..1e15).contains(&n.abs()))
    {
        return Value::from_number(n.trunc()).to_bits();
    }
    if (v.is_undefined() || v.is_null() || v.is_bool()) && (radix == 0 || (2..=10).contains(&radix))
    {
        return Value::from_number(f64::NAN).to_bits();
    }
    SENTINEL
}
/// What a fast `Object.assign` source contributes, or why it is not fast.
enum FastSource {
    /// Nullish source or one with no own enumerable string keys.
    Skip,
    /// A plain source and the keys to copy from its shape.
    Copy {
        from: ObjectId,
        header: crate::heap::ObjHeader,
        keys: Arc<[crate::vm::name_lists::ShapeKey]>,
    },
    /// Page code or an exotic object must decide this source.
    Slow,
}
/// A fast `Object.assign` destination header, or `None` for the slow path.
fn fast_assign_dest(vm: &Vm, dest: ObjectId) -> Option<crate::heap::ObjHeader> {
    let header = vm.heap.header(dest);
    let bad = crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_IS_PROTO;
    if header.kind != ObjectKind::Ordinary
        || header.flags & bad != 0
        || header.flags & crate::heap::FLAG_EXTENSIBLE == 0
        || header.elements.is_some()
        || vm.global_object == Some(dest)
        || !(header.shape == ShapeId::EMPTY || header.shape.is_dynamic())
    {
        return None;
    }
    Some(header)
}
/// Whether `Object.assign` can copy `src` without running page code or touching elements.
fn can_fast_assign_source(vm: &mut Vm, src: Value) -> bool {
    if src.is_nullish() {
        return true;
    }
    let Some(from) = src.as_object() else {
        return false;
    };
    let header = vm.heap.header(from);
    if header.kind != ObjectKind::Ordinary
        || header.flags & crate::heap::FLAG_EXOTIC != 0
        || header.elements.is_some()
        || vm.global_object == Some(from)
    {
        return false;
    }
    header.shape == ShapeId::EMPTY
        || (header.shape.is_dynamic() && shape_has_no_symbols_cached(vm, header.shape))
}
/// Collects the keys fast `Object.assign` copies from `src`, before any write.
fn fast_assign_source(vm: &mut Vm, src: Value) -> FastSource {
    if src.is_nullish() {
        return FastSource::Skip;
    }
    if !can_fast_assign_source(vm, src) {
        return FastSource::Slow;
    }
    let Some(from) = src.as_object() else {
        return FastSource::Slow;
    };
    let header = vm.heap.header(from);
    if header.shape == ShapeId::EMPTY {
        return FastSource::Skip;
    }
    let Some(keys) = crate::vm::name_lists::own_shape_keys(vm, header.shape) else {
        return FastSource::Slow;
    };
    if keys.len() > 60 {
        return FastSource::Slow;
    }
    if keys.is_empty() {
        return FastSource::Skip;
    }
    FastSource::Copy { from, header, keys }
}
/// Whether `source`'s keys may be written onto `dest` without calling page code.
fn source_assignable(
    vm: &mut Vm,
    dest: ObjectId,
    dst_header: crate::heap::ObjHeader,
    source: &FastSource,
) -> bool {
    match source {
        FastSource::Skip => true,
        FastSource::Copy { keys, .. } => keys_assignable(vm, dest, dst_header, &keys[..]),
        FastSource::Slow => false,
    }
}
/// Copies the own slots `keys` of `from` onto `dest` without running page code.
fn copy_assign_keys(
    vm: &mut Vm,
    dest: ObjectId,
    from: ObjectId,
    src_header: crate::heap::ObjHeader,
    keys: &[crate::vm::name_lists::ShapeKey],
) -> bool {
    let rests = vm.heap.rests(true);
    let mut ok = true;
    for key in keys {
        let value = vm::read_own_slot(vm, from, src_header, key.offset);
        if !crate::vm::plain_object::assign(vm, dest, key.atom, value) {
            ok = false;
            break;
        }
    }
    vm.heap.rests(rests);
    ok
}
/// `Object.assign(target, source)` for plain objects, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_object_assign(target: u64, source: u64) -> u64 {
    let vm = vm();
    let Some(dest) = Value::from_bits(target).as_object() else {
        return SENTINEL;
    };
    let src = Value::from_bits(source);
    if src.is_nullish() {
        return target;
    }
    if let Some(from) = src.as_object()
        && from != dest
        && crate::builtins::object::copy::assign_empty_plain(vm, dest, from)
    {
        return target;
    }
    let (from, src_header, keys) = match fast_assign_source(vm, src) {
        FastSource::Skip => return target,
        FastSource::Slow => return SENTINEL,
        FastSource::Copy { from, header, keys } => (from, header, keys),
    };
    let Some(dst_header) = fast_assign_dest(vm, dest) else {
        return SENTINEL;
    };
    if !keys_assignable(vm, dest, dst_header, &keys[..]) {
        return SENTINEL;
    }
    if from == dest {
        return target;
    }
    if copy_assign_keys(vm, dest, from, src_header, &keys[..]) {
        target
    } else {
        SENTINEL
    }
}
/// `Object.assign(target, source1, source2)` for plain objects, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_object_assign3(target: u64, source1: u64, source2: u64) -> u64 {
    let vm = vm();
    let Some(dest) = Value::from_bits(target).as_object() else {
        return SENTINEL;
    };
    let s1 = Value::from_bits(source1);
    let s2 = Value::from_bits(source2);
    if s1.as_object() == Some(dest) || s2.as_object() == Some(dest) {
        return SENTINEL;
    }
    let Some(dst_header) = fast_assign_dest(vm, dest) else {
        return SENTINEL;
    };
    let second = match fast_assign_source(vm, s2) {
        FastSource::Slow => return SENTINEL,
        other => other,
    };
    if dst_header.shape == ShapeId::EMPTY && source_assignable(vm, dest, dst_header, &second) {
        if let Some(from1) = s1.as_object()
            && crate::builtins::object::copy::assign_empty_plain(vm, dest, from1)
        {
            return match second {
                FastSource::Skip => target,
                FastSource::Copy { from, header, keys }
                    if copy_assign_keys(vm, dest, from, header, &keys[..]) =>
                {
                    target
                }
                _ => SENTINEL,
            };
        }
        if s1.is_nullish()
            && let Some(from2) = s2.as_object()
            && crate::builtins::object::copy::assign_empty_plain(vm, dest, from2)
        {
            return target;
        }
    }
    let first = match fast_assign_source(vm, s1) {
        FastSource::Slow => return SENTINEL,
        other => other,
    };
    if !source_assignable(vm, dest, dst_header, &first)
        || !source_assignable(vm, dest, dst_header, &second)
    {
        return SENTINEL;
    }
    for source in [&first, &second] {
        if let FastSource::Copy { from, header, keys } = source
            && !copy_assign_keys(vm, dest, *from, *header, &keys[..])
        {
            return SENTINEL;
        }
    }
    target
}
/// Whether every source key may be written onto `dest` without calling page code.
fn keys_assignable(
    vm: &mut Vm,
    dest: ObjectId,
    header: crate::heap::ObjHeader,
    keys: &[crate::vm::name_lists::ShapeKey],
) -> bool {
    let cap = u32::from(header.inline_cap);
    let room = vm.heap.outside_room(dest);
    for key in keys {
        let slot = if header.shape.is_dynamic() {
            vm.heap.shapes.lookup(header.shape, key.atom)
        } else {
            None
        };
        if let Some(slot) = slot {
            let writable = slot.flags.is_writable() && !slot.flags.is_accessor();
            let offset = u32::from(slot.offset);
            let stored = offset < cap || ((offset - cap) as usize) < room;
            if !writable || !stored {
                return false;
            }
            continue;
        }
        if !crate::vm::ic::may_add(vm, header.proto, key.atom) {
            return false;
        }
    }
    true
}
/// `this.splice(start, deleteCount)` for a plain dense array, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_splice2(this: u64, start: u64, delete_count: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(this).as_object() else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    let bad = crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_IS_PROTO
        | crate::heap::FLAG_SHARED_ELEMENTS;
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
        || header.flags & bad != 0
        || header.flags & crate::heap::FLAG_EXTENSIBLE == 0
    {
        return SENTINEL;
    }
    let epoch = vm.heap.shapes.global_proto_epoch();
    if *super::array_species_epoch() != epoch {
        if !super::clean_array_species(vm) {
            return SENTINEL;
        }
        *super::array_species_epoch() = vm.heap.shapes.global_proto_epoch();
    }
    let (Some(start_i), Some(count_i)) = (
        Value::from_bits(start).as_i32(),
        Value::from_bits(delete_count).as_i32(),
    ) else {
        return SENTINEL;
    };
    let len = header.elements.map_or(0, |e| vm.heap.elements.len(e));
    let s = if start_i < 0 {
        let sum = i64::from(len) + i64::from(start_i);
        if sum <= 0 { 0 } else { sum as u32 }
    } else {
        (start_i as u32).min(len)
    };
    let remaining = len - s;
    let del = if count_i <= 0 {
        0
    } else {
        (count_i as u32).min(remaining)
    };
    if del == 0 {
        return dense_array_of(vm, ElementsKind::Empty);
    }
    let moved = u64::from(remaining);
    if vm.fuel != u64::MAX && vm.charge_work(moved).is_err() {
        return SENTINEL;
    }
    let Some(eid) = header.elements else {
        return SENTINEL;
    };
    let kind = vm.heap.elements.get(eid);
    match kind {
        Some(ElementsKind::PackedI32(_))
        | Some(ElementsKind::PackedF64(_))
        | Some(ElementsKind::InlineI32 { .. }) => {}
        Some(ElementsKind::InlineValue(v)) => {
            if s == 0 && v.is_empty() {
                return SENTINEL;
            }
        }
        Some(ElementsKind::PackedValues(data)) => {
            if data
                .get(s as usize..)
                .is_some_and(|slice| slice.iter().any(|value| value.is_empty()))
            {
                return SENTINEL;
            }
        }
        _ => return SENTINEL,
    }
    let rests = vm.heap.rests(true);
    let Some(deleted) = splice_take(vm, eid, s as usize, del as usize) else {
        vm.heap.rests(rests);
        return SENTINEL;
    };
    let result = dense_array_of(vm, deleted);
    vm.heap.rests(rests);
    result
}
/// Removes `count` dense elements at `start` and returns them as their own array kind.
fn splice_take(
    vm: &mut Vm,
    elements: crate::value::ElementsId,
    start: usize,
    count: usize,
) -> Option<ElementsKind> {
    let mut slot = vm.heap.elements.get_mut(elements)?;
    let end = start + count;
    Some(match &mut *slot {
        ElementsKind::PackedI32(data) => {
            let deleted: Vec<i32> = data.drain(start..end).collect();
            if deleted.is_empty() {
                ElementsKind::Empty
            } else {
                ElementsKind::PackedI32(deleted)
            }
        }
        ElementsKind::PackedF64(data) => {
            let deleted: Vec<f64> = data.drain(start..end).collect();
            if deleted.is_empty() {
                ElementsKind::Empty
            } else {
                ElementsKind::PackedF64(deleted)
            }
        }
        ElementsKind::PackedValues(data) => {
            let deleted: Vec<Value> = data.drain(start..end).collect();
            if deleted.is_empty() {
                ElementsKind::Empty
            } else {
                ElementsKind::PackedValues(deleted)
            }
        }
        ElementsKind::InlineI32 { len, data } => {
            let n = usize::from(*len);
            if end > n {
                return None;
            }
            let deleted = if count == 0 {
                ElementsKind::Empty
            } else if count <= 3 {
                let mut out = [0i32; 3];
                out[..count].copy_from_slice(&data[start..end]);
                ElementsKind::InlineI32 {
                    len: count as u8,
                    data: out,
                }
            } else {
                ElementsKind::PackedI32(data[start..end].to_vec())
            };
            data.copy_within(end..n, start);
            *len = (n - count) as u8;
            deleted
        }
        ElementsKind::InlineValue(v) => {
            if start == 0 && count == 1 {
                let old = *v;
                *slot = ElementsKind::Empty;
                ElementsKind::InlineValue(old)
            } else {
                return None;
            }
        }
        ElementsKind::Empty | ElementsKind::Sparse(_) => return None,
    })
}
/// Allocates a dense array with `kind` as its elements.
fn dense_array_of(vm: &mut Vm, kind: ElementsKind) -> u64 {
    let mut header = crate::heap::ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = vm.intrinsics.array_proto;
    header.elements = match kind {
        ElementsKind::Empty => None,
        kind => Some(vm.heap.alloc_elements(kind)),
    };
    let rests = vm.heap.rests(true);
    let array = vm.heap.alloc_object(crate::heap::SlabClass::Class0, header);
    vm.heap.rests(rests);
    Value::from_object(array).to_bits()
}
/// `array.unshift(value)` for a plain extensible dense array, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_unshift1(object: u64, value: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(object).as_object() else {
        return SENTINEL;
    };
    let val = Value::from_bits(value);
    let mut header = vm.heap.header(id);
    let blocked = crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_IS_PROTO
        | crate::heap::FLAG_SHARED_ELEMENTS;
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
        || header.flags & blocked != 0
        || header.flags & crate::heap::FLAG_EXTENSIBLE == 0
        || !crate::vm::inherits_no_index(vm, header.proto)
        || val.is_empty()
    {
        return SENTINEL;
    }
    let len = match header.elements {
        None => 0,
        Some(eid) => match vm.heap.elements.get(eid) {
            Some(ElementsKind::Sparse(_)) | None => return SENTINEL,
            Some(kind) => kind.len(),
        },
    };
    if len >= crate::builtins::MAX_DENSE_ARRAY_LEN - 1 || len >= 60_000 {
        return SENTINEL;
    }
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(len) + 1).is_err() {
        return SENTINEL;
    }
    let Some(eid) = header.elements else {
        let kind = if val.is_i32() {
            ElementsKind::PackedI32(vec![val.as_i32_unchecked()])
        } else {
            ElementsKind::PackedValues(vec![val])
        };
        header.elements = Some(vm.heap.alloc_elements(kind));
        vm.heap.set_header(id, &header);
        return Value::from_i32(1).to_bits();
    };
    let Some(mut slot) = vm.heap.elements.get_mut(eid) else {
        return SENTINEL;
    };
    let empty = matches!(&*slot, ElementsKind::Empty);
    if empty {
        slot.set(0, val);
        return Value::from_i32(1).to_bits();
    }
    if matches!(
        &*slot,
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_)
    ) {
        slot.materialize_vec();
    }
    let packed_i32 = matches!(&*slot, ElementsKind::PackedI32(_));
    let packed_f64 = matches!(&*slot, ElementsKind::PackedF64(_));
    if packed_i32 && !val.is_i32() {
        if val.is_number() {
            slot.promote_to_f64();
        } else {
            slot.promote_to_values();
        }
    } else if packed_f64 && !val.is_number() {
        slot.promote_to_values();
    }
    let new_len = match &mut *slot {
        ElementsKind::PackedI32(data) => {
            data.insert(0, val.as_i32_unchecked());
            data.len() as u32
        }
        ElementsKind::PackedF64(data) => {
            data.insert(0, val.as_f64().unwrap_or(f64::NAN));
            data.len() as u32
        }
        ElementsKind::PackedValues(data) => {
            data.insert(0, val);
            data.len() as u32
        }
        ElementsKind::Empty
        | ElementsKind::Sparse(_)
        | ElementsKind::InlineI32 { .. }
        | ElementsKind::InlineValue(_) => return SENTINEL,
    };
    Value::from_i32(new_len as i32).to_bits()
}
/// A plain data property descriptor read from a shaped descriptor object.
struct PlainDesc {
    value: Option<Value>,
    writable: Option<bool>,
    enumerable: Option<bool>,
    configurable: Option<bool>,
}
/// The descriptor fields that must not be inherited from a prototype object.
const DESC_FIELDS: [Atom; 6] = [
    Atom::ENUMERABLE,
    Atom::CONFIGURABLE,
    Atom::VALUE,
    Atom::WRITABLE,
    Atom::GET,
    Atom::SET,
];
/// Whether a string key may be an array index, or its text cannot be read quickly.
fn key_may_be_index(vm: &Vm, id: StringId) -> bool {
    match vm.heap.strings.text(id) {
        Some(crate::string::Text::Latin1(bytes)) => {
            bytes.first().is_some_and(|b| b.is_ascii_digit())
        }
        Some(crate::string::Text::Utf16(units)) => {
            units.first().is_some_and(|&u| (0x30..=0x39).contains(&u))
        }
        Some(crate::string::Text::Wide(wide)) => wide
            .unit_at(0)
            .is_some_and(|unit| (0x30..=0x39).contains(&unit)),
        None => true,
    }
}
/// Reads `desc_id` as a plain data property descriptor, or `None` for the slow path.
fn read_plain_desc(
    vm: &mut Vm,
    desc_id: ObjectId,
    desc_header: crate::heap::ObjHeader,
) -> Option<PlainDesc> {
    if vm.global_object == Some(desc_id)
        || desc_header.kind != ObjectKind::Ordinary
        || desc_header.flags & crate::heap::FLAG_EXOTIC != 0
        || desc_header.elements.is_some()
        || !(desc_header.shape == ShapeId::EMPTY || desc_header.shape.is_dynamic())
        || !crate::vm::name_lists::has_no_desc_fields(vm, desc_header.proto, &DESC_FIELDS)
    {
        return None;
    }
    let mut desc = PlainDesc {
        value: None,
        writable: None,
        enumerable: None,
        configurable: None,
    };
    let mut cursor = desc_header.shape;
    while cursor.is_dynamic() {
        let node = vm.heap.shapes.shape(cursor)?;
        let slot = node.last_slot();
        let atom = node.last_atom();
        cursor = node.parent().unwrap_or(ShapeId::EMPTY);
        let field = matches!(
            atom,
            Atom::ENUMERABLE
                | Atom::CONFIGURABLE
                | Atom::VALUE
                | Atom::WRITABLE
                | Atom::GET
                | Atom::SET
        );
        if !field {
            continue;
        }
        if slot.flags.is_accessor() {
            return None;
        }
        let found = vm::read_own_slot(vm, desc_id, desc_header, slot.offset);
        if found.is_empty() {
            return None;
        }
        match atom {
            Atom::ENUMERABLE => desc.enumerable = Some(vm::to_boolean(vm, found)),
            Atom::CONFIGURABLE => desc.configurable = Some(vm::to_boolean(vm, found)),
            Atom::WRITABLE => desc.writable = Some(vm::to_boolean(vm, found)),
            Atom::VALUE => desc.value = Some(found),
            _ => return None,
        }
    }
    Some(desc)
}
/// Defines a data property that `obj_id` already has, else returns `SENTINEL`.
fn define_existing_data(
    vm: &mut Vm,
    obj_id: ObjectId,
    slot: PropSlot,
    desc: &PlainDesc,
    obj: u64,
) -> u64 {
    if slot.flags.is_accessor() || !slot.flags.contains(PropertyFlags::CONFIGURABLE) {
        return SENTINEL;
    }
    let enumerable = desc
        .enumerable
        .unwrap_or(slot.flags.contains(PropertyFlags::ENUMERABLE));
    let configurable = desc.configurable.unwrap_or(true);
    let writable = desc.writable.unwrap_or(slot.flags.is_writable());
    let mut flags = PropertyFlags::NONE;
    if enumerable {
        flags = flags.union(PropertyFlags::ENUMERABLE);
    }
    if configurable {
        flags = flags.union(PropertyFlags::CONFIGURABLE);
    }
    if writable {
        flags = flags.union(PropertyFlags::WRITABLE);
    }
    if flags != slot.flags {
        return SENTINEL;
    }
    if let Some(value) = desc.value
        && vm::write_own_slot(vm, obj_id, slot.offset, value).is_err()
    {
        return SENTINEL;
    }
    obj
}
/// Defines a new data property on plain shaped `obj_id`, else returns `SENTINEL`.
fn define_new_data(
    vm: &mut Vm,
    obj_id: ObjectId,
    header: crate::heap::ObjHeader,
    atom: Atom,
    desc: &PlainDesc,
    obj: u64,
) -> u64 {
    let mut flags = PropertyFlags::NONE;
    if desc.writable.unwrap_or(false) {
        flags = flags.union(PropertyFlags::WRITABLE);
    }
    if desc.enumerable.unwrap_or(false) {
        flags = flags.union(PropertyFlags::ENUMERABLE);
    }
    if desc.configurable.unwrap_or(false) {
        flags = flags.union(PropertyFlags::CONFIGURABLE);
    }
    let next = vm.heap.shapes.transition(header.shape, atom, flags);
    if next == ShapeId::DICT {
        return SENTINEL;
    }
    let Some(next_shape) = vm.heap.shapes.shape(next) else {
        return SENTINEL;
    };
    let offset = next_shape.last_slot().offset;
    let value = desc.value.unwrap_or(Value::UNDEFINED);
    if vm::write_own_slot(vm, obj_id, offset, value).is_err() {
        return SENTINEL;
    }
    vm.heap.set_shape(obj_id, next);
    obj
}
/// `Object.defineProperty(obj, key, desc)` for a plain object data property, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_define_property(obj: u64, key: u64, desc: u64) -> u64 {
    let vm = vm();
    let Some(obj_id) = Value::from_bits(obj).as_object() else {
        return SENTINEL;
    };
    let Some(key_id) = Value::from_bits(key).as_string() else {
        return SENTINEL;
    };
    let Some(desc_id) = Value::from_bits(desc).as_object() else {
        return SENTINEL;
    };
    if key_may_be_index(vm, key_id) {
        return SENTINEL;
    }
    let desc_header = vm.heap.header(desc_id);
    let Some(plain) = read_plain_desc(vm, desc_id, desc_header) else {
        return SENTINEL;
    };
    let header = vm.heap.header(obj_id);
    let blocked = crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_IS_PROTO;
    if header.kind != ObjectKind::Ordinary
        || header.flags & blocked != 0
        || header.flags & crate::heap::FLAG_EXTENSIBLE == 0
        || header.elements.is_some()
        || vm.global_object == Some(obj_id)
        || !(header.shape == ShapeId::EMPTY || header.shape.is_dynamic())
    {
        return SENTINEL;
    }
    let atom = string_to_atom(vm, key_id);
    let slot = if header.shape == ShapeId::EMPTY {
        None
    } else {
        vm.heap.shapes.lookup(header.shape, atom)
    };
    match slot {
        Some(slot) => define_existing_data(vm, obj_id, slot, &plain, obj),
        None => define_new_data(vm, obj_id, header, atom, &plain, obj),
    }
}
