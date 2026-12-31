// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `%RegExpStringIteratorPrototype%` and fast `matchAll` creation, stepping, and collection.
//! Iterators keep matcher and input in inline slots so no state array or dict lookup is needed.

use super::*;
use alloc::vec::Vec;

use crate::builtins::array_ops::kind_from_values_owned;
use crate::builtins::string_ops::{is_lead, is_trail};
use crate::builtins::regexp_cache::ScratchGuard;
use crate::heap::{ObjHeader, RegExpProtocol};
use crate::realm::IteratorIds;

/// Unique header tag identifying `%RegExpStringIterator%` instances without a hidden dict key.
/// Distinct from collection iterator tags so `header.aux_u32` rejects foreign receivers in O(1).
pub(crate) const REGEXP_STRING_ITER: u32 = 0x4b53_7201;

const ITER_DONE: u64 = 1 << 0;
const ITER_GLOBAL: u64 = 1 << 1;
const ITER_UNICODE: u64 = 1 << 2;
const SLOT_MATCHER: u8 = 0;
const SLOT_INPUT: u8 = 1;

fn parent_iterator_proto(vm: &mut Vm) -> Option<Oid> {
    let iterator_atom = vm.atoms.intern("Iterator");
    let iterator = vm.global_binding(iterator_atom)?.value.as_object()?;
    let proto_atom = crate::atom::Atom::PROTOTYPE;
    let mut host = crate::DefaultHost;
    get_property(vm, &mut host, V::from_object(iterator), proto_atom)
        .ok()?
        .as_object()
}

#[inline(never)]
pub(super) fn install_iterator_proto(vm: &mut Vm) -> R<()> {
    let parent = parent_iterator_proto(vm).or(vm.intrinsics.object_proto);
    let proto_id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        parent,
    );
    vm.root_temp(V::from_object(proto_id));
    ensure_dict(vm, proto_id);
    let next_fn = native_function(vm, Atom::NEXT, "next", regexp_match_all_next, 0);
    vm.root_temp(next_fn);
    dict_put_atom(vm, proto_id, Atom::NEXT, METHOD, next_fn);
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, "RegExp String Iterator");
    vm.root_temp(tag);
    dict_put_atom(vm, proto_id, tag_atom, PFlags::CONFIGURABLE, tag);
    vm.intrinsics.regexp_iterator = IteratorIds {
        proto: Some(proto_id),
        next: next_fn.as_object(),
    };
    Ok(())
}

/// Allocates a `%RegExpStringIterator%` cell before its empty dict so `gc_zeal` never sweeps an
/// unattached dict slot, then writes matcher and input directly into inline slots 0 and 1.
fn create_iterator_obj(vm: &mut Vm, matcher: V, input: V, global: bool, unicode: bool) -> R<V> {
    let proto = vm
        .intrinsics
        .regexp_iterator
        .proto
        .ok_or_else(|| type_err("missing RegExp String Iterator prototype"))?;
    let flags = (u64::from(global) * ITER_GLOBAL) | (u64::from(unicode) * ITER_UNICODE);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = Some(proto);
    header.aux_u32 = REGEXP_STRING_ITER;
    header.payload = flags;
    #[cfg(feature = "gc_zeal")]
    let id = {
        let base = vm.enter_roots();
        vm.root_temp(matcher);
        vm.root_temp(input);
        let id = vm.rooted_alloc_object(SlabClass::Class1, header);
        vm.exit_roots(base);
        id
    };
    #[cfg(not(feature = "gc_zeal"))]
    let id = vm.rooted_alloc_object(SlabClass::Class1, header);
    let dict_raw = vm.heap.dicts.alloc_raw(DictObject::new());
    header.shape = ShapeId::DICT;
    header.aux = dict_raw;
    header.inline_cap = SlabClass::Class1.inline_slots();
    vm.heap.set_header(id, &header);
    vm.heap.set_inline_fresh(id, SLOT_MATCHER, matcher);
    vm.heap.set_inline_fresh(id, SLOT_INPUT, input);
    Ok(V::from_object(id))
}

fn create_plain_match_all(vm: &mut Vm, plain: plain::PlainRx, input: Sid) -> R<V> {
    let start = plain::length_of(plain.last_index);
    let proto = vm.intrinsics.regexp_proto;
    #[cfg(feature = "gc_zeal")]
    let matcher_id = {
        let base = vm.enter_roots();
        vm.root_temp(sv(plain.data.source));
        vm.root_temp(sv(input));
        let id = alloc_regexp(
            vm,
            plain.data.source,
            plain.data.flags_bits,
            plain.data.compiled,
            proto,
        );
        vm.exit_roots(base);
        id
    };
    #[cfg(not(feature = "gc_zeal"))]
    let matcher_id = alloc_regexp(
        vm,
        plain.data.source,
        plain.data.flags_bits,
        plain.data.compiled,
        proto,
    );
    if start != 0 {
        vm.heap.set_inline_primitive(matcher_id, 0, vnum(start));
    }
    let global = plain.flags.0 & Flags::GLOBAL != 0;
    let unicode = plain.flags.0 & (Flags::UNICODE | Flags::UNICODE_SETS) != 0;
    create_iterator_obj(vm, V::from_object(matcher_id), sv(input), global, unicode)
}

/// Runs `String.prototype.matchAll` directly for an intact plain RegExp and string receiver.
/// Leaves non-strings, custom species, and patched symbols to the general protocol.
pub(crate) fn match_all_text(vm: &mut Vm, rx: V, receiver: V) -> Option<R<V>> {
    let input = receiver.as_string()?;
    let plain = plain::plain_rx(vm, rx)?;
    if !plain.protocol.has(RegExpProtocol::MATCH)
        || !plain.protocol.has(RegExpProtocol::MATCH_ALL)
        || !split::species_is_builtin(vm)
    {
        return None;
    }
    if plain.flags.0 & Flags::GLOBAL == 0 {
        return Some(Err(type_err(
            "String.prototype.matchAll called with a non-global RegExp argument",
        )));
    }
    Some(create_plain_match_all(vm, plain, input))
}

/// Implements `RegExp.prototype[Symbol.matchAll]`.
/// Clones plain RegExps directly when `Symbol.species` is untouched, falling back otherwise.
pub fn regexp_match_all(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    this.as_object()
        .ok_or_else(|| type_err("RegExp matchAll called on non-object"))?;
    let input = str_arg(vm, host, this, arg(args, 0))?;
    if let Some(plain) = plain::plain_rx(vm, this)
        && plain.protocol.has(RegExpProtocol::MATCH)
        && split::species_is_builtin(vm)
    {
        return create_plain_match_all(vm, plain, input);
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let input_value = sv(input);
        vm.root_temp(input_value);
        let ctor = species_constructor(vm, host, this)?;
        vm.root_temp(ctor);
        let flags = flags_string(vm, host, this)?;
        let flags_value = sval(vm, &flags);
        vm.root_temp(flags_value);
        let matcher = construct_function(vm, host, ctor, &[this, flags_value], ctor)?;
        vm.root_temp(matcher);
        let last = prop(vm, host, this, "lastIndex")?;
        vm.root_temp(last);
        let last_len = to_length(vm, host, last)?;
        set_last_index(vm, host, matcher, vnum(last_len))?;
        let unicode = flags.contains('u') || flags.contains('v');
        let global = flags.contains('g');
        create_iterator_obj(vm, matcher, input_value, global, unicode)
    })
}

#[inline(always)]
fn set_iter_done(vm: &mut Vm, id: Oid) {
    let mut header = vm.heap.header(id);
    header.payload |= ITER_DONE;
    vm.heap.set_header(id, &header);
}

#[inline(always)]
pub(super) fn advance_units(vm: &Vm, input: Sid, pos: u32, unicode: bool) -> u32 {
    let next = pos.saturating_add(1);
    if !unicode || vm.heap.strings.is_ascii(input) {
        return next;
    }
    let first = vm.heap.strings.code_unit_at(input, pos);
    let second = vm.heap.strings.code_unit_at(input, next);
    match (first, second) {
        (Some(first), Some(second)) if is_lead(first) && is_trail(second) => next + 1,
        _ => next,
    }
}

#[inline(always)]
fn is_match_all_iter_header(header: ObjHeader) -> bool {
    header.aux_u32 == REGEXP_STRING_ITER
        && header.kind == ObjectKind::Ordinary
        && header.shape == ShapeId::DICT
}

#[inline(always)]
fn is_intact_match_all_iter(vm: &mut Vm, id: Oid) -> bool {
    let header = vm.heap.header(id);
    is_match_all_iter_header(header)
        && header.proto == vm.intrinsics.regexp_iterator.proto
        && crate::vm::regexp_iter_self_intact(vm)
        && vm
            .heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|d| d.is_empty())
}

/// Runs one matchAll step against an intact plain RegExp, updating `lastIndex` and `ITER_DONE`
/// before allocating the match array so neither object needs rooting across the allocation.
fn step_plain_match_all(
    vm: &mut Vm,
    host: H<'_>,
    iter_id: Oid,
    plain: plain::PlainRx,
    input: Sid,
    global: bool,
    unicode: bool,
) -> R<Option<V>> {
    let tracked = plain.flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let start = if tracked {
        plain::length_of(plain.last_index)
    } else {
        0
    };
    if start > u64::from(vm.heap.strings.len(input)) {
        if tracked {
            plain::store_last_index_direct(vm, plain.id, plain.place, plain.last_index_raw, 0)?;
        }
        set_iter_done(vm, iter_id);
        return Ok(None);
    }
    let mut guard = ScratchGuard::take();
    let outcome = engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
        compiled.exec_simple_fuel(vm, input, start as u32, guard.get_mut())
    })?;
    match outcome {
        engine::SimpleExec::Miss => {
            if tracked {
                plain::store_last_index_direct(vm, plain.id, plain.place, plain.last_index_raw, 0)?;
            }
            set_iter_done(vm, iter_id);
            Ok(None)
        }
        engine::SimpleExec::Hit(range) => {
            update_after_match(
                vm,
                iter_id,
                plain,
                input,
                global,
                unicode,
                range.start == range.end,
                range.end as u32,
            )?;
            let captures = guard.get_mut().captures();
            legacy::record_scratch_id(vm, plain.id, input, &range, captures);
            let packed = (range.start as u64) | ((range.end as u64) << 32);
            Ok(Some(fast_exec::build_simple_match_array(
                vm, input, packed, captures,
            )))
        }
        engine::SimpleExec::Complex(None) => {
            if tracked {
                plain::store_last_index_direct(vm, plain.id, plain.place, plain.last_index_raw, 0)?;
            }
            set_iter_done(vm, iter_id);
            Ok(None)
        }
        engine::SimpleExec::Complex(Some(matched)) => {
            update_after_match(
                vm,
                iter_id,
                plain,
                input,
                global,
                unicode,
                matched.range.is_empty(),
                matched.range.end,
            )?;
            legacy::record_match_id(vm, plain.id, input, &matched);
            build_match_array(vm, host, input, &matched).map(Some)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn update_after_match(
    vm: &mut Vm,
    iter_id: Oid,
    plain: plain::PlainRx,
    input: Sid,
    global: bool,
    unicode: bool,
    empty: bool,
    end: u32,
) -> R<()> {
    if !global {
        set_iter_done(vm, iter_id);
        if plain.flags.0 & Flags::STICKY != 0 {
            plain::store_last_index_direct(vm, plain.id, plain.place, plain.last_index_raw, end)?;
        }
        return Ok(());
    }
    let next = if empty {
        advance_units(vm, input, end, unicode)
    } else {
        end
    };
    plain::store_last_index_direct(vm, plain.id, plain.place, plain.last_index_raw, next)
}

/// Advances a `%RegExpStringIterator%` without allocating a `{ value, done }` result object.
/// Used by `next()`, `advance_builtin`, and fallback paths that already expect `Option<Value>`.
pub(crate) fn match_all_iter_step(vm: &mut Vm, host: H<'_>, this: V) -> R<Option<V>> {
    let id = this
        .as_object()
        .ok_or_else(|| type_err("RegExp String Iterator next called on non-object"))?;
    let header = vm.heap.header(id);
    if !is_match_all_iter_header(header) {
        return Err(type_err("incompatible RegExp String Iterator receiver"));
    }
    vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
    if header.payload & ITER_DONE != 0 {
        return Ok(None);
    }
    let rx = vm.heap.inline_value(id, SLOT_MATCHER);
    let input = vm.heap.inline_value(id, SLOT_INPUT);
    let input_id = input
        .as_string()
        .ok_or_else(|| type_err("invalid matchAll iterator"))?;
    let global = header.payload & ITER_GLOBAL != 0;
    let unicode = header.payload & ITER_UNICODE != 0;
    if let Some(plain) = plain::plain_rx(vm, rx) {
        return step_plain_match_all(vm, host, id, plain, input_id, global, unicode);
    }
    step_slow_match_all(vm, host, id, rx, input_id, global, unicode)
}

#[cold]
#[inline(never)]
fn step_slow_match_all(
    vm: &mut Vm,
    host: H<'_>,
    id: Oid,
    rx: V,
    input_id: Sid,
    global: bool,
    unicode: bool,
) -> R<Option<V>> {
    with_roots(vm, |vm| {
        vm.root_temp(V::from_object(id));
        vm.root_temp(rx);
        vm.root_temp(sv(input_id));
        let result = exec_abstract(vm, host, rx, input_id)?;
        vm.root_temp(result);
        if result.is_nullish() {
            set_iter_done(vm, id);
            return Ok(None);
        }
        if !global {
            set_iter_done(vm, id);
            return Ok(Some(result));
        }
        let match_id = result_zero(vm, host, result)?;
        if vm.heap.strings.len(match_id) == 0 {
            let last = get_last_index(vm, host, rx)?;
            let idx = to_length(vm, host, last)?;
            let next = advance_index(vm, input_id, idx, unicode);
            set_last_index(vm, host, rx, vnum(next))?;
        }
        Ok(Some(result))
    })
}

pub(super) fn regexp_match_all_next(vm: &mut Vm, host: H<'_>, this: V, _: &[V]) -> R<V> {
    match match_all_iter_step(vm, host, this)? {
        Some(value) => crate::vm::make_iter_result(vm, value, false),
        None => crate::vm::make_iter_result(vm, V::UNDEFINED, true),
    }
}

/// Steps an intact plain `%RegExpStringIterator%` from a `for-of` loop without `{ value, done }`.
/// Returns `None` if `RegExp.prototype.exec` or the matcher was replaced so `exec_ext` handles it.
pub(crate) fn step_match_all_iter(vm: &mut Vm, id: Oid) -> Option<R<Option<V>>> {
    let header = vm.heap.header(id);
    if !is_match_all_iter_header(header) {
        return None;
    }
    if header.payload & ITER_DONE != 0 {
        return Some(Ok(None));
    }
    let rx = vm.heap.inline_value(id, SLOT_MATCHER);
    let input_id = vm.heap.inline_value(id, SLOT_INPUT).as_string()?;
    let plain = plain::plain_rx(vm, rx)?;
    if let Err(err) = vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP) {
        return Some(Err(err));
    }
    let global = header.payload & ITER_GLOBAL != 0;
    let unicode = header.payload & ITER_UNICODE != 0;
    let mut host = crate::DefaultHost;
    Some(step_plain_match_all(
        vm, &mut host, id, plain, input_id, global, unicode,
    ))
}

fn try_fast_ascii_ranges(
    vm: &mut Vm,
    plain: plain::PlainRx,
    input: Sid,
) -> R<Option<Vec<Range<u32>>>> {
    engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
        let Some(fast) = compiled.fast_ascii().filter(|f| f.supports_capture_free()) else {
            return Ok(None);
        };
        let Some((len, ranges)) = vm.heap.strings.fast_ascii_bytes(input).map(|bytes| {
            let slice = bytes.as_bytes();
            (slice.len(), fast.find_all(slice))
        }) else {
            return Ok(None);
        };
        vm.charge_work(len.max(1) as u64)?;
        if !ranges.is_empty() {
            vm.charge_work((ranges.len() as u64).saturating_mul(crate::vm::NATIVE_WORK_PER_STEP))?;
        }
        if let Some(last) = ranges.last() {
            legacy::record_match_only(vm, input, last.start, last.end);
        }
        Ok(Some(ranges))
    })
}

fn try_fast_ascii_ranges_direct(
    vm: &mut Vm,
    plain: plain::PlainRx,
    input: Sid,
    max_len: usize,
) -> Option<Vec<Range<u32>>> {
    engine::with_cached_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
        let fast = compiled
            .fast_ascii()
            .filter(|f| f.supports_capture_free())?;
        let (len, ranges) = vm.heap.strings.fast_ascii_bytes(input).map(|bytes| {
            let slice = bytes.as_bytes();
            (slice.len(), fast.find_all(slice))
        })?;
        if ranges.len() > max_len {
            return None;
        }
        let work = (len.max(1) as u64)
            .saturating_add((ranges.len() as u64).saturating_mul(crate::vm::NATIVE_WORK_PER_STEP));
        let units = u32::try_from(work).ok()?;
        if !vm.try_charge_work(units) {
            return None;
        }
        if let Some(last) = ranges.last() {
            legacy::record_match_only(vm, input, last.start, last.end);
        }
        Some(ranges)
    })
}

fn finish_fast_match_all(vm: &mut Vm, id: Oid, input: Sid, ranges: Vec<Range<u32>>) -> V {
    set_iter_done(vm, id);
    if ranges.is_empty() {
        return crate::vm::new_array(vm, ElementsKind::Empty);
    }
    #[cfg(feature = "gc_zeal")]
    let root_base = {
        let base = vm.enter_roots();
        vm.root_temp(sv(input));
        base
    };
    let mut out = Vec::with_capacity(ranges.len());
    for range in ranges {
        let packed = u64::from(range.start) | (u64::from(range.end) << 32);
        let item = fast_exec::build_match_array_0(vm, input, packed, fast_exec::NO_SINGLE);
        #[cfg(feature = "gc_zeal")]
        vm.root_temp(item);
        out.push(item);
    }
    let array = crate::vm::new_array(vm, kind_from_values_owned(out));
    #[cfg(feature = "gc_zeal")]
    vm.exit_roots(root_base);
    array
}

/// Collects an intact fast-ASCII `%RegExpStringIterator%` directly, skipping `collect_plain`.
/// Returns `None` without mutating state on misses, captures, non-ASCII, or insufficient fuel.
#[inline(never)]
pub(crate) fn collect_match_all_direct(vm: &mut Vm, id: Oid, max_len: usize) -> Option<V> {
    if !is_intact_match_all_iter(vm, id) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.payload & ITER_DONE != 0 {
        return Some(crate::vm::new_array(vm, ElementsKind::Empty));
    }
    let rx = vm.heap.inline_value(id, SLOT_MATCHER);
    let input = vm.heap.inline_value(id, SLOT_INPUT).as_string()?;
    let plain = plain::plain_rx(vm, rx)?;
    let global = header.payload & ITER_GLOBAL != 0;
    let tracked = plain.flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let start = if tracked {
        plain::length_of(plain.last_index)
    } else {
        0
    };
    if !global || start != 0 || plain.flags.0 & Flags::STICKY != 0 {
        return None;
    }
    let ranges = try_fast_ascii_ranges_direct(vm, plain, input, max_len)?;
    Some(finish_fast_match_all(vm, id, input, ranges))
}

/// Collects every remaining match of an intact `%RegExpStringIterator%` into a dense array.
/// Checks `header.aux_u32` inline so `Map` and `Set` iterators skip the call in `collect_plain`.
#[inline(always)]
pub(crate) fn collect_match_all_iter(vm: &mut Vm, host: H<'_>, id: Oid) -> R<Option<V>> {
    if vm.heap.header(id).aux_u32 != REGEXP_STRING_ITER {
        return Ok(None);
    }
    collect_match_all_iter_inner(vm, host, id)
}

#[inline(never)]
fn collect_match_all_iter_inner(vm: &mut Vm, host: H<'_>, id: Oid) -> R<Option<V>> {
    if !is_intact_match_all_iter(vm, id) {
        return Ok(None);
    }
    let header = vm.heap.header(id);
    if header.payload & ITER_DONE != 0 {
        return Ok(Some(crate::vm::new_array(vm, ElementsKind::Empty)));
    }
    let rx = vm.heap.inline_value(id, SLOT_MATCHER);
    let Some(input) = vm.heap.inline_value(id, SLOT_INPUT).as_string() else {
        return Ok(None);
    };
    let Some(plain) = plain::plain_rx(vm, rx) else {
        return Ok(None);
    };
    let global = header.payload & ITER_GLOBAL != 0;
    let unicode = header.payload & ITER_UNICODE != 0;
    let tracked = plain.flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let start = if tracked {
        plain::length_of(plain.last_index)
    } else {
        0
    };
    if global
        && start == 0
        && plain.flags.0 & Flags::STICKY == 0
        && let Some(ranges) = try_fast_ascii_ranges(vm, plain, input)?
    {
        if ranges.len() > crate::builtins::MAX_DENSE_ARRAY_LEN as usize {
            return Ok(None);
        }
        return Ok(Some(finish_fast_match_all(vm, id, input, ranges)));
    }
    collect_plain_loop(vm, host, id, rx, input, global, unicode)
}

fn collect_plain_loop(
    vm: &mut Vm,
    host: H<'_>,
    id: Oid,
    rx: V,
    input: Sid,
    global: bool,
    unicode: bool,
) -> R<Option<V>> {
    #[cfg(feature = "gc_zeal")]
    let root_base = {
        let base = vm.enter_roots();
        vm.root_temp(V::from_object(id));
        vm.root_temp(rx);
        vm.root_temp(sv(input));
        base
    };
    let mut out = Vec::new();
    let outcome = (|| -> R<()> {
        while vm.heap.header(id).payload & ITER_DONE == 0 {
            vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
            let Some(plain) = plain::plain_rx(vm, rx) else {
                break;
            };
            let Some(item) = step_plain_match_all(vm, host, id, plain, input, global, unicode)?
            else {
                break;
            };
            #[cfg(feature = "gc_zeal")]
            vm.root_temp(item);
            out.push(item);
        }
        Ok(())
    })();
    let result = outcome.map(|()| Some(crate::vm::new_array(vm, kind_from_values_owned(out))));
    #[cfg(feature = "gc_zeal")]
    vm.exit_roots(root_base);
    result
}

/// Appends every remaining match of an intact `%RegExpStringIterator%` into a multi-part spread.
/// Checks `header.aux_u32` inline so non-RegExp iterators pay one word compare in `flatten_plain`.
#[inline(always)]
pub(crate) fn flatten_match_all_iter(
    vm: &mut Vm,
    host: H<'_>,
    id: Oid,
    out: &mut Vec<V>,
) -> R<bool> {
    if vm.heap.header(id).aux_u32 != REGEXP_STRING_ITER {
        return Ok(false);
    }
    flatten_match_all_iter_inner(vm, host, id, out)
}

#[inline(never)]
fn flatten_match_all_iter_inner(vm: &mut Vm, host: H<'_>, id: Oid, out: &mut Vec<V>) -> R<bool> {
    if !is_intact_match_all_iter(vm, id) {
        return Ok(false);
    }
    let header = vm.heap.header(id);
    if header.payload & ITER_DONE != 0 {
        return Ok(true);
    }
    let rx = vm.heap.inline_value(id, SLOT_MATCHER);
    let Some(input) = vm.heap.inline_value(id, SLOT_INPUT).as_string() else {
        return Ok(false);
    };
    let Some(plain) = plain::plain_rx(vm, rx) else {
        return Ok(false);
    };
    let global = header.payload & ITER_GLOBAL != 0;
    let unicode = header.payload & ITER_UNICODE != 0;
    let tracked = plain.flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let start = if tracked {
        plain::length_of(plain.last_index)
    } else {
        0
    };
    if global
        && start == 0
        && plain.flags.0 & Flags::STICKY == 0
        && let Some(ranges) = try_fast_ascii_ranges(vm, plain, input)?
    {
        set_iter_done(vm, id);
        out.try_reserve(ranges.len())
            .map_err(|_| err(ErrorKind::RangeError, "Invalid array length"))?;
        for range in ranges {
            let packed = u64::from(range.start) | (u64::from(range.end) << 32);
            let item = fast_exec::build_match_array_0(vm, input, packed, fast_exec::NO_SINGLE);
            vm.root_temp(item);
            out.push(item);
        }
        return Ok(true);
    }
    while vm.heap.header(id).payload & ITER_DONE == 0 {
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        let Some(plain) = plain::plain_rx(vm, rx) else {
            return Ok(false);
        };
        let Some(item) = step_plain_match_all(vm, host, id, plain, input, global, unicode)? else {
            break;
        };
        vm.root_temp(item);
        out.push(item);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    #[test]
    fn match_all_iterator_steps_share_the_result_shape_and_notice_changes() {
        let source = r#"
(() => {
  const out = [];
  const text = "a1 bb22 ccc333";
  const all = [...text.matchAll(/[a-z]+/g)];
  out.push(all.length + ":" + all.map((m) => m[0]).join(","));
  out.push(all[0].index + ":" + String(all[0].done) + ":" + all[0].input);
  const it = text.matchAll(/([0-9]+)/g);
  const first = it.next();
  out.push(Object.keys(first).join(",") + ":" + first.done + ":" + first.value[1]);
  out.push(it.next().value[1] + ":" + it.next().value[1] + ":" + it.next().done);
  const once = /a/[Symbol.matchAll]("aa");
  const one = once.next();
  out.push(one.done + ":" + one.value[0] + ":" + once.next().done);
  out.push([..."ab".matchAll(/(?:)/g)].map((m) => m.index).join(","));
  const saved = RegExp.prototype.exec;
  RegExp.prototype.exec = function (s) { const r = saved.call(this, s); if (r) r[0] = r[0].toUpperCase(); return r };
  out.push([...text.matchAll(/[a-z]+/g)].map((m) => m[0]).join(","));
  RegExp.prototype.exec = saved;
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("matchAll"),
            concat!(
                "3:a,bb,ccc|0:undefined:a1 bb22 ccc333|value,done:false:1|",
                "22:333:true|false:a:true|0,1,2|A,BB,CCC"
            )
        );
    }

    #[test]
    fn match_all_fast_paths_and_edge_cases() {
        let source = r#"
(() => {
    const text = "Contact ann@example.com or +1 (555) 010-9999 before 2024-03-15.";
    const words = [...text.matchAll(/[a-z]+/g)];
    const fromWords = Array.from(text.matchAll(/[a-z]+/g));
    const forOf = [];
    for (const m of text.matchAll(/[a-z]+/g)) forOf.push(m[0] + "@" + m.index);
    const multi = ["H", ...text.matchAll(/[a-z]+/g), "T"];

    const reLi = /[a-z]+/g;
    reLi.lastIndex = 8;
    const fromLi = [...text.matchAll(reLi)].map((m) => m[0]);
    const origLi = reLi.lastIndex;

    const reSticky = /[a-z]+/gy;
    reSticky.lastIndex = 8;
    const stickyRes = [...text.matchAll(reSticky)].map((m) => m[0] + "@" + m.index);
    const stickyOrigLi = reSticky.lastIndex;

    const reNamed = /(?<yr>\d{4})-(?<mo>\d{2})-(?<dy>\d{2})/dg;
    const named = [...text.matchAll(reNamed)];
    const nm = named[0];

    const uEmpty = [..."a\uD83D\uDE00b".matchAll(/(?:)/gu)].map((m) => m.index).join(",");
    const vEmpty = [..."a\uD83D\uDE00b".matchAll(/(?:)/gv)].map((m) => m.index).join(",");
    const plainEmpty = [..."a\uD83D\uDE00b".matchAll(/(?:)/g)].map((m) => m.index).join(",");

    let nonGlobalErr = "";
    try { "abc".matchAll(/a/); } catch (e) { nonGlobalErr = e.name; }
    let stickyOnlyErr = "";
    try { "abc".matchAll(/a/y); } catch (e) { stickyOnlyErr = e.name; }

    const symNonGlobal = [.../a/[Symbol.matchAll]("aaa")].map((m) => m[0] + "@" + m.index);
    const strArg = [..."a1a2".matchAll("a")].map((m) => m.index).join(",");

    const half = text.matchAll(/[a-z]+/g);
    const first = half.next().value[0];
    const rest = [...half].map((m) => m[0]);
    const again = [...half].length;

    const legacyTarget = "x1 y22";
    [...legacyTarget.matchAll(/([a-z])(\d+)/g)];
    const legacy = RegExp.$1 + ":" + RegExp.$2 + ":" + RegExp.lastMatch;

    return [
        words.length + ":" + fromWords.length + ":" + (words[0].input === text) + ":" + words[0].groups,
        forOf.join(","),
        multi[0] + ":" + multi.length + ":" + multi[multi.length - 1],
        fromLi.join(",") + "|li=" + origLi,
        stickyRes.join(",") + "|sli=" + stickyOrigLi,
        nm.groups.yr + "-" + nm.groups.mo + "-" + nm.groups.dy + "|proto="
            + (Object.getPrototypeOf(nm.groups) === null) + "|idx=" + nm.indices[1].join(":"),
        uEmpty + "|" + vEmpty + "|" + plainEmpty,
        nonGlobalErr + ":" + stickyOnlyErr,
        symNonGlobal.join(",") + "|str=" + strArg,
        first + "|" + rest.join(",") + "|" + again,
        legacy,
    ].join(" ; ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("matchAll fast paths"),
            concat!(
                "6:6:true:undefined ; ontact@1,ann@8,example@12,com@20,or@24,before@45 ; ",
                "H:8:T ; ann,example,com,or,before|li=8 ; ann@8|sli=8 ; ",
                "2024-03-15|proto=true|idx=52:56 ; 0,1,3,4|0,1,3,4|0,1,2,3,4 ; ",
                "TypeError:TypeError ; a@0|str=0,2 ; ontact|ann,example,com,or,before|0 ; ",
                "y:22:y22"
            )
        );
    }

    #[test]
    fn match_all_guards_and_mid_loop_mutations() {
        let source = r#"
(() => {
    const s = "a1 b2 c3";
    [...s.matchAll(/[a-z]+/g)];
    for (const _ of s.matchAll(/[a-z]+/g)) {}

    const iterProto = Object.getPrototypeOf("".matchAll(/a/g));
    const origNext = iterProto.next;
    let nextCalls = 0;
    iterProto.next = function () {
        nextCalls++;
        return origNext.call(this);
    };
    let patchedSpread;
    let patchedForOf = 0;
    try {
        patchedSpread = [...s.matchAll(/[a-z]+/g)].map((m) => m[0]).join(",");
        for (const m of s.matchAll(/[a-z]+/g)) patchedForOf++;
    } finally {
        iterProto.next = origNext;
    }

    const ownIter = s.matchAll(/[a-z]+/g);
    ownIter.next = () => ({ value: ["own"], done: true });
    const ownSpread = [...ownIter].length;

    const origSpeciesDesc = Object.getOwnPropertyDescriptor(RegExp, Symbol.species);
    let speciesCalls = 0;
    Object.defineProperty(RegExp, Symbol.species, {
        configurable: true,
        get() {
            speciesCalls++;
            return function (re, flags) {
                return new RegExp("b", flags);
            };
        },
    });
    let speciesRes;
    try {
        speciesRes = [...s.matchAll(/[a-z]+/g)].map((m) => m[0]).join(",");
    } finally {
        Object.defineProperty(RegExp, Symbol.species, origSpeciesDesc);
    }

    const origMatchAll = RegExp.prototype[Symbol.matchAll];
    RegExp.prototype[Symbol.matchAll] = function () { return ["custom"].values(); };
    let symRes;
    try {
        symRes = [...s.matchAll(/[a-z]+/g)].join(",");
    } finally {
        RegExp.prototype[Symbol.matchAll] = origMatchAll;
    }

    const origMatch = RegExp.prototype[Symbol.match];
    RegExp.prototype[Symbol.match] = false;
    let matchOffRes;
    try {
        matchOffRes = [..."x/a/y".matchAll(/a/)].map((m) => m[0]).join(",");
    } finally {
        RegExp.prototype[Symbol.match] = origMatch;
    }

    const origExec = RegExp.prototype.exec;
    const midLoopHits = [];
    let iterCount = 0;
    try {
        for (const m of s.matchAll(/[a-z]+/g)) {
            midLoopHits.push(m[0]);
            if (++iterCount === 1) {
                RegExp.prototype.exec = function (str) {
                    const r = origExec.call(this, str);
                    if (r) r[0] = r[0].toUpperCase();
                    return r;
                };
            }
        }
    } finally {
        RegExp.prototype.exec = origExec;
    }

    let retCalls = 0;
    iterProto.return = function () { retCalls++; return { done: true }; };
    try {
        for (const m of s.matchAll(/[a-z]+/g)) break;
    } finally {
        delete iterProto.return;
    }

    const restored = [...s.matchAll(/[a-z]+/g)].map((m) => m[0]).join(",");

    return [
        nextCalls + ":" + patchedSpread + ":" + patchedForOf,
        ownSpread,
        speciesCalls + ":" + speciesRes,
        symRes,
        matchOffRes,
        midLoopHits.join(","),
        retCalls,
        restored,
    ].join(" ; ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("matchAll guards"),
            "8:a,b,c:3 ; 0 ; 1:b ; custom ; a ; a,B,C ; 1 ; a,b,c"
        );
    }

    #[test]
    fn match_all_fast_path_observes_match_symbol_lookup() {
        let source = r#"
(() => {
    const saved = RegExp.prototype[Symbol.match];
    let gets = 0;
    Object.defineProperty(RegExp.prototype, Symbol.match, {
        configurable: true,
        get() {
            gets++;
            return saved;
        },
    });
    try {
        const it = /a/g[Symbol.matchAll]("aa");
        return gets + ":" + it.next().value[0];
    } finally {
        Object.defineProperty(RegExp.prototype, Symbol.match, {
            value: saved,
            writable: true,
            enumerable: false,
            configurable: true,
        });
    }
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("matchAll @@match lookup"),
            "1:a"
        );
    }
}
