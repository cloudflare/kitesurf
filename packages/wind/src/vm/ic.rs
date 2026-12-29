// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parameterized CacheIR-style inline caches for property, element, and global access.


use super::prop_policy::{
    allows_fast_transition_raw, creates_on_first_use, is_global, is_kind_computed_atom,
};
use super::property::write_own_slot;

mod addition_tests;
#[cfg(test)]
mod length_tests;
#[cfg(test)]
pub(super) use accessors::{fast_native_getter_tag, typed_length_fill};
use accessors::{pic_typed_length, view_elsewhere};
    Found, GETTER_SLOTS, NATIVE_AB_BYTE_LENGTH, NATIVE_DV_BYTE_LENGTH, NATIVE_MAP_SIZE,
    NATIVE_SET_SIZE, ProtoCache, accessor as proto_accessor, accessor_target_at,
    accessor_target_ordinary, describe, find, inherited, is_absent_in_shape, lookup,
    note_getter_miss, place, place_inline, probe_has_on_proto, probe_or_search,

/// Raw pinned pointers used by the out-of-line cache-hit fast path.
#[derive(Clone, Copy)]
pub(crate) struct RawView {
    pub cells: *mut u64,
    pub pics: *const PicTable,
}

/// Whether a site can have found an accessor, so the miss path has to ask for one.
#[inline(always)]
pub(crate) fn may_have_accessor(aux: u32) -> bool {
    let kind = aux & 0xFF;
    kind == IcKind::Accessor as u32
        || kind == IcKind::Polymorphic as u32
        || kind == IcKind::Megamorphic as u32
}

/// Applies a cached inline PIC property write without re-entering the IC.
#[inline(never)]
pub(crate) fn fast_pic_set(
    vm: &mut Vm,
    value: Value,
) -> bool {
        return false;
    }
    let shape = shape_word as u32;
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
                }
            }
            kind if kind == IcKind::TransitionInline as u32 => {
                }
            }
        }
    }
}

#[inline(always)]
fn view_cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
}

#[inline(always)]
fn fast_transition_set(
    vm: &mut Vm,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let base = view_cell_base(id);
    let word_index = base + 4 + offset;
    let (word0, word3) = unsafe {
            return false;
        }
        (word0, word3)
    };
    let flags = word3 & u64::from(FLAG_EXTENSIBLE | FLAG_IS_PROTO);
    if flags != u64::from(FLAG_EXTENSIBLE) || offset >= ((word3 >> 24) & 0xFF) as u32 {
        return false;
    }
    }
    }
    unsafe {
    }
    true
}

        Some(proto) => proto_cache::inherited_allows_addition(vm, proto, atom),
        None => true,
    }
}

#[inline(always)]
pub(super) fn fast_set_prop(
    vm: &mut Vm,
    target: Value,
    value: Value,
    defines: bool,
) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    } else if kind == IcKind::TransitionInline as u32 {
    } else {
}

    } else if kind == IcKind::Dictionary as u32 {
        !defines && overwrite_dictionary(vm, id, cache.atom, value)
fn overwrite_dictionary(vm: &mut Vm, id: ObjectId, atom: crate::atom::Atom, value: Value) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary || header.shape != ShapeId::DICT || is_global(vm, id) {
        return false;
    }
    if header.elements.is_some() && super::property_cold::atom_index(vm, atom).is_some() {
        return false;
    }
    let dicts = &mut vm.heap.dicts;
    let Some(place) = dicts
        .get_raw(header.aux)
        .and_then(|dict| dict.position(atom))
    else {
        return false;
    };
    let Some(mut dict) = dicts.get_raw_mut_storing_at(header.aux, place, value) else {
        return false;
    };
    let Some(entry) = dict.entry_mut(place) else {
        return false;
    };
    if entry.atom != atom || entry.flags.is_accessor() || !entry.flags.is_writable() {
        return false;
    }
    entry.value = value;
    true
}

    if header.kind != ObjectKind::Ordinary || header.flags & FLAG_IS_PROTO != 0 || is_global(vm, id)
#[inline(always)]
        return false;
    }
}

    }
}

#[inline(never)]
    let base = view_cell_base(id);
    unsafe {
        }
        if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
        }
/// Reads a property of a dictionary object. `EMPTY` leaves the read to the general path.
#[inline(never)]
    let base = view_cell_base(id);
    // only trailing free pages), and no `cells` reallocation runs before these three loads.
    let (word0, word1, word3) = unsafe {
        (
            *cells.add(base as usize),
            *cells.add(base as usize + 1),
            *cells.add(base as usize + 3),
        )
    };
    if word0 as u32 != ShapeId::DICT.0
        || !super::prop_policy::dict_cache_allows(((word3 >> 16) & 0xFF) as u8)
    {
        return Value::EMPTY;
    }
    let Some(dict) = vm.heap.dicts.get_raw((word1 >> 32) as u32) else {
        return Value::EMPTY;
    };
        if entry.flags.is_accessor() || entry.value.is_empty() {
            return Value::EMPTY;
        }
        return entry.value;
    }
    // A closure or boxed string creates some names on first use; the general path does that.
    if creates_on_first_use(vm, vm.heap.header(id), atom) {
        return Value::EMPTY;
    }
    // Not own: the shared table answers for the chain above, as `find_by_name` does.
    match ObjectId::from_raw((word0 >> 32) as u32) {
        None => Value::UNDEFINED,
    }
}

fn view_pic_get(
    view: RawView,
    vm: &mut Vm,
    atom: Atom,
    table_index: u32,
    recv: Value,
    id: ObjectId,
) -> Value {
/// Scans PIC slots starting at `start_idx` for non-own cache kinds or slots beyond the first two.
    recv: Value,
    start_idx: usize,
    let shape_word = header_word(cells, id, 0);
    let shape = shape_word as u32;
    let proto = ObjectId::from_raw((shape_word >> 32) as u32);
            continue;
        }
                let word3 = header_word(cells, id, 3);
                }
            }
            kind if kind == IcKind::ProtoConst as u32 => {
                let holder = table.slot_or_target[index];
                if holder != proto_cache::NO_HOLDER.0
                    && header_word(cells, proto, 0) as u32 == holder
                {
                    let proto_word3 = header_word(cells, proto, 3);
                    let value = own_value(vm, cells, proto, proto_word3, aux >> 8);
                    if !value.is_empty() {
                        return value;
                    }
                }
                return proto_cache::probe_or_search(vm, proto, atom);
            }
            kind if kind == IcKind::ArrayLength as u32 => {
                let word3 = header_word(cells, id, 3);
                if shape == ShapeId::DICT.0 || ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
                    continue;
                }
            }
                    header_word(cells, id, 3),
                    recv,
                    header_word(cells, id, 3),
                    recv,
            _ => {}
        }
    }
}

    recv: Value,
        return view_pic_get(view, vm, atom, (slot_aux >> 32) as u32, recv, id);
}

/// Looks up a member of a string or number that the cached shortcut did not answer.
#[cold]
#[inline(never)]
/// Resolves a cached property hit without touching the chunk IC slot.
#[inline(always)]
pub(crate) fn fast_get_other(
    vm: &mut Vm,
    view: RawView,
    obj: Value,
    if let Some(id) = obj.as_object() {
        if kind == IcKind::ProtoConst as u32 {
        }
        return fast_get_object_rest(vm, view, ic_index, slot_aux, kind, obj, id);
        }
        }
            }
        return MethodHit::from_value(fast_get_object_rest(
            vm, view, ic_index, slot_aux, kind, obj, id,
        ));
    }
}

#[inline(always)]
pub(crate) fn element_value_to_index(vm: &Vm, key: Value) -> Option<u32> {
    if let Some(index) = key.as_i32() {
        return u32::try_from(index).ok();
    }
    if key.is_f64() {
        let number = key.as_f64_unchecked();
            return Some(number as u32);
        }
    }
    let _ = (key, vm);
    None
}
