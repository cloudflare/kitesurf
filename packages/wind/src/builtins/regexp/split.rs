// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `RegExp.prototype[Symbol.split]` for a RegExp that no script changed.
//! The specification tries a sticky copy of the RegExp at every index. A search finds the same
//! first index where it matches, so one pass over the matches gives the same pieces.

use alloc::vec::Vec;

use super::plain::{PlainRx, is_native, plain_rx};
use super::*;
use crate::heap::RegExpProtocol;

/// Returns `None` when a script could see the difference or when a sticky pattern or a limit
/// needs the general way.
pub(super) fn split(vm: &mut Vm, rx: V, input: Sid, limit: V) -> R<Option<V>> {
    if !limit.is_undefined() || vm.heap.strings.len(input) == 0 {
        return Ok(None);
    }
    let Some(plain) = plain_rx(vm, rx).filter(|_| species_is_builtin(vm)) else {
        return Ok(None);
    };
    if plain.flags.0 & Flags::STICKY != 0 {
        return Ok(None);
    }
    split_plain(vm, plain, input).map(Some)
}

/// Runs `input.split(rx, limit)` directly when `rx` is a plain non-sticky RegExp with built-in
/// `Symbol.split` and `Symbol.species`, and `limit` is undefined.
pub(crate) fn split_text(vm: &mut Vm, rx: V, input: V, limit: V) -> Option<R<V>> {
    let input = input.as_string()?;
    if !limit.is_undefined() || vm.heap.strings.len(input) == 0 {
        return None;
    }
    let plain = plain_rx(vm, rx)?;
    let ok = plain.protocol.has(RegExpProtocol::SPLIT)
        && plain.flags.0 & Flags::STICKY == 0
        && species_is_builtin(vm);
    ok.then(|| split_plain(vm, plain, input))
}

#[inline(never)]
pub(crate) fn split_shortcut(vm: &mut Vm, rx: V, input: Sid) -> V {
    if vm.heap.strings.len(input) == 0 {
        return V::EMPTY;
    }
    let Some(plain) = plain_rx(vm, rx) else {
        return V::EMPTY;
    };
    if !plain.protocol.has(RegExpProtocol::SPLIT)
        || plain.flags.0 & Flags::STICKY != 0
        || !species_is_builtin(vm)
    {
        return V::EMPTY;
    }
    split_plain(vm, plain, input).unwrap_or(V::EMPTY)
}

fn make_single_string_array(vm: &mut Vm, input: Sid) -> V {
    let value = sv(input);
    #[cfg(feature = "gc_zeal")]
    let id = vm.with_root(value, |vm| {
        fresh_object(
            vm,
            ObjectKind::Array,
            SlabClass::Class0,
            ShapeId::DENSE_ARRAY,
            vm.intrinsics.array_proto,
        )
    });
    #[cfg(not(feature = "gc_zeal"))]
    let id = fresh_object(
        vm,
        ObjectKind::Array,
        SlabClass::Class0,
        ShapeId::DENSE_ARRAY,
        vm.intrinsics.array_proto,
    );
    let elements = vm.heap.alloc_elements(ElementsKind::InlineValue(value));
    let mut header = vm.heap.header(id);
    header.elements = Some(elements);
    vm.heap.set_header(id, &header);
    V::from_object(id)
}

fn split_plain(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<V> {
    let found = match engine::exec_split_cached(vm, plain.id, &plain.data, plain.flags, input)? {
        Some(found) => found,
        None => engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
            compiled.exec_split_fuel(vm, input)
        })?,
    };
    let size = vm.heap.strings.len(input);
    match found {
        engine::GlobalMatches::Empty => Ok(make_single_string_array(vm, input)),
        engine::GlobalMatches::Ranges(ranges) => {
            let mut values = Vec::with_capacity(ranges.len() + 1);
            let mut from = 0u32;
            for range in &ranges {
                if range.end == from {
                    continue;
                }
                values.push(slice_value(vm, input, &(from..range.start)));
                from = range.end;
            }
            values.push(slice_value(vm, input, &(from..size)));
            make_array_owned(vm, values)
        }
        engine::GlobalMatches::Full(found) => {
            let mut values = Vec::with_capacity(found.len() + 1);
            let mut from = 0u32;
            for matched in &found {
                if matched.range.end == from {
                    continue;
                }
                values.push(slice_value(vm, input, &(from..matched.range.start)));
                for capture in &matched.captures {
                    let value = capture
                        .as_ref()
                        .map_or(V::UNDEFINED, |range| slice_value(vm, input, range));
                    values.push(value);
                }
                from = matched.range.end;
            }
            values.push(slice_value(vm, input, &(from..size)));
            make_array_owned(vm, values)
        }
    }
}

/// Whether a plain RegExp makes its copy with the built-in constructor.
pub(super) fn species_is_builtin(vm: &mut Vm) -> bool {
    let constructor = vm.atoms.intern("constructor");
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let entry = crate::builtins::object::own_entry(vm, proto, constructor);
    let Some(ctor) = entry
        .filter(|entry| !entry.flags.is_accessor())
        .map(|entry| entry.value)
    else {
        return false;
    };
    let species = Atom::from_symbol(SYMBOL_SPECIES);
    is_native(vm, ctor, regexp_ctor)
        && ctor
            .as_object()
            .and_then(|id| crate::builtins::object::own_entry(vm, id, species))
            .is_some_and(|entry| is_species_getter(vm, entry.value))
}

/// All built-in getters with this name return `this`. The compiler can keep several copies of
/// such a small function, so its address does not identify it.
fn is_species_getter(vm: &Vm, getter: V) -> bool {
    let Some(header) = getter.as_object().map(|id| vm.heap.header(id)) else {
        return false;
    };
    header.kind == ObjectKind::NativeFn
        && vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| vm.atoms.resolve(native.name) == Some("get [Symbol.species]"))
}
