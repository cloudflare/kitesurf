// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp-aware string methods, string iterators, Annex B HTML, and URI globals.

#[cfg(feature = "intl")]
#[rustfmt::skip]
#[path = "../intl/collator.rs"]
mod collator;

use crate::atom::Atom;
use crate::builtins::object::{define_data, get_global, own_entry, set_function_meta};
use crate::builtins::proxy::is_callable_value as is_callable;
use crate::builtins::regexp::{match_all_text, match_text, replace_text, search_text, split_text};
use crate::builtins::symbol::{
    SYMBOL_MATCH, SYMBOL_MATCH_ALL, SYMBOL_REPLACE, SYMBOL_SEARCH, SYMBOL_SPLIT,
};
use crate::builtins::uri;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_CTOR, Heap, ObjectKind, SlabClass};
use crate::shape::PropertyFlags;
use crate::string::Text;
use crate::value::{ElementsId, ObjectId, ShapeId, StringId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm};

use super::replace::{Replacement, replace, replace_all_plain, replace_first};
use super::string_ops;
use super::{SYMBOL_ITERATOR, require_coercible};
use crate::builtins::shared::{alloc_shared_array, alloc_shared_owner_empty, finish_split_array};
use crate::builtins::{
    Host, R, arg, err, fresh_object, global_fn, make_array_owned, method, sval, to_bool, to_num,
    to_str, with_roots,
};
use crate::vm::name_lists::{find_split, insert_split, mark_split_seen};

const METHOD_FLAGS: PropertyFlags =
    PropertyFlags(PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0);

fn sv(id: StringId) -> Value {
    Value::from_string(id)
}

fn symbol_property(vm: &mut Vm, host: Host<'_>, target: Value, symbol: SymbolId) -> R<Value> {
    let key = Atom::from_symbol(symbol);
    crate::vm::get_property(vm, host, target, key)
}

pub(super) fn is_regexp(vm: &mut Vm, host: Host<'_>, value: Value) -> R<bool> {
    let Some(id) = value.as_object() else {
        return Ok(false);
    };
    let matcher = symbol_property(vm, host, value, SYMBOL_MATCH)?;
    if !matcher.is_nullish() {
        return Ok(to_bool(vm, matcher));
    }
    Ok(vm.heap.kind_of(id) == ObjectKind::RegExp)
}

fn regexp_create(vm: &mut Vm, host: Host<'_>, pattern: Value, flags: Value) -> R<Value> {
    let ctor = vm
        .intrinsics
        .regexp_ctor
        .map(Value::from_object)
        .ok_or_else(|| err(ErrorKind::TypeError, "RegExp constructor is missing"))?;
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        vm.root_temp(pattern);
        vm.root_temp(flags);
        let pattern = if pattern.is_undefined() {
            pattern
        } else {
            let value = Value::from_string(to_str(vm, host, pattern)?);
            vm.root_temp(value);
            value
        };
        crate::vm::construct_value_inner(vm, host, ctor, &[pattern, flags])
    })
}

fn call_symbol_method(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    symbol: SymbolId,
    args: &[Value],
) -> R<Option<Value>> {
    let method = symbol_property(vm, host, target, symbol)?;
    if method.is_nullish() {
        return Ok(None);
    }
    if !is_callable(vm, method) {
        return Err(err(ErrorKind::TypeError, "Symbol method is not a function"));
    }
    let result = with_roots(vm, |vm| {
        vm.root_temp(method);
        for &value in args {
            vm.root_temp(value);
        }
        vm.call_value(method, target, args, &mut *host)
    })?;
    Ok(Some(result))
}

/// The well-known-symbol protocol shared by `match` and `matchAll`.
enum SymbolOp {
    Match,
    MatchAll,
}

fn symbol_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], op: SymbolOp) -> R<Value> {
    let fast_match = matches!(op, SymbolOp::Match);
    let (symbol, create_flags, global_check, missing) = match op {
        SymbolOp::Match => (SYMBOL_MATCH, None, None, "RegExp @@match is not a function"),
        SymbolOp::MatchAll => (
            SYMBOL_MATCH_ALL,
            Some("g"),
            Some("String.prototype.matchAll called with a non-global RegExp argument"),
            "RegExp @@matchAll is not a function",
        ),
    };
    let receiver = require_coercible(this)?;
    let regexp = arg(args, 0);
    if regexp.is_object() {
        let fast = if fast_match {
            match_text(vm, &mut *host, regexp, receiver)
        } else {
            match_all_text(vm, regexp, receiver)
        };
        if let Some(result) = fast {
            return result;
        }
    }
    with_roots(vm, |vm| {
        vm.root_temp(receiver);
        vm.root_temp(regexp);
        if regexp.is_object() {
            if let Some(message) = global_check
                && is_regexp(vm, &mut *host, regexp)?
            {
                require_global_flags(vm, &mut *host, regexp, message)?;
            }
            if let Some(result) = call_symbol_method(vm, &mut *host, regexp, symbol, &[receiver])? {
                return Ok(result);
            }
        }
        let input = to_str(vm, &mut *host, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let flags = match create_flags {
            Some(text) => sval(vm, text),
            None => Value::UNDEFINED,
        };
        let rx = regexp_create(vm, &mut *host, regexp, flags)?;
        vm.root_temp(rx);
        call_symbol_method(vm, &mut *host, rx, symbol, &[input_value])?
            .ok_or_else(|| err(ErrorKind::TypeError, missing))
    })
}

fn s_match(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    symbol_call(vm, host, this, args, SymbolOp::Match)
}

fn s_search(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = require_coercible(this)?;
    let regexp = arg(args, 0);
    if regexp.is_object()
        && let Some(result) = search_text(vm, regexp, receiver)
    {
        return result;
    }
    with_roots(vm, |vm| {
        vm.root_temp(receiver);
        vm.root_temp(regexp);
        if regexp.is_object()
            && let Some(result) =
                call_symbol_method(vm, &mut *host, regexp, SYMBOL_SEARCH, &[receiver])?
        {
            return Ok(result);
        }
        let input = to_str(vm, &mut *host, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let rx = regexp_create(vm, &mut *host, regexp, Value::UNDEFINED)?;
        vm.root_temp(rx);
        match call_symbol_method(vm, &mut *host, rx, SYMBOL_SEARCH, &[input_value])? {
            Some(result) => Ok(result),
            None => Err(err(
                ErrorKind::TypeError,
                "RegExp @@search is not a function",
            )),
        }
    })
}

fn s_match_all(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    symbol_call(vm, host, this, args, SymbolOp::MatchAll)
}

fn to_index(vm: &mut Vm, host: Host<'_>, value: Value) -> R<u32> {
    Ok(to_num(vm, host, value)?.max(0.0).min(f64::from(u32::MAX)) as u32)
}

fn s_iter(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let receiver = require_coercible(this)?;
    let input = to_str(vm, host, receiver)?;
    let proto = vm
        .global_binding(Atom::STRING_ITER_PROTO)
        .map(|binding| binding.value)
        .and_then(Value::as_object)
        .ok_or_else(|| {
            err(
                ErrorKind::InternalError,
                "String iterator prototype missing",
            )
        })?;
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            Some(proto),
        );
        let object = Value::from_object(id);
        vm.root_temp(object);
        let flags = PropertyFlags::WRITABLE;
        let _ = define_data(vm, id, Atom::STRING_ITER_TARGET, sv(input), flags);
        let _ = define_data(vm, id, Atom::STRING_ITER_INDEX, Value::from_i32(0), flags);
        Ok(object)
    })
}

fn s_iter_next(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "bad iterator receiver"));
    };
    let target = own_entry(vm, id, Atom::STRING_ITER_TARGET)
        .ok_or_else(|| err(ErrorKind::TypeError, "bad iterator receiver"))?
        .value;
    let input = target
        .as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid String iterator"))?;
    let index_value = own_entry(vm, id, Atom::STRING_ITER_INDEX)
        .ok_or_else(|| err(ErrorKind::TypeError, "bad iterator receiver"))?
        .value;
    let index = to_index(vm, host, index_value)?;
    let Some((id, next)) = vm.heap.strings.next_code_point(input, index) else {
        return crate::vm::make_iter_result(vm, Value::UNDEFINED, true);
    };
    let piece = sv(id);
    with_roots(vm, |vm| {
        vm.root_temp(piece);
        let index = Atom::STRING_ITER_INDEX;
        crate::vm::set_property(vm, host, this, index, Value::from_u32(next), false)?;
        crate::vm::make_iter_result(vm, piece, false)
    })
}

fn require_global_flags(vm: &mut Vm, host: Host<'_>, regexp: Value, message: &str) -> R<()> {
    let flags_atom = vm.atoms.intern("flags");
    let flags = crate::vm::get_property(vm, host, regexp, flags_atom)?;
    if flags.is_nullish() {
        return Err(err(ErrorKind::TypeError, "flags is not coercible"));
    }
    vm.root_temp(flags);
    let flags_id = to_str(vm, host, flags)?;
    if !vm
        .heap
        .strings
        .code_units(flags_id)
        .contains(&u16::from(b'g'))
    {
        return Err(err(ErrorKind::TypeError, message));
    }
    Ok(())
}

fn do_replace(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], all: bool) -> R<Value> {
    let receiver = require_coercible(this)?;
    let search = arg(args, 0);
    let replace_value = arg(args, 1);
    if let (Some(input), Some(pattern), Some(template)) = (
        receiver.as_string(),
        search.as_string(),
        replace_value.as_string(),
    ) {
        let fast = if all {
            replace_all_plain(&mut vm.heap.strings, [input, pattern, template])
        } else {
            replace_first(&mut vm.heap.strings, [input, pattern, template])
        };
        if let Some((result, work)) = fast {
            vm.charge_work(work)?;
            return Ok(sv(result));
        }
        let replacement = Replacement::template(&mut vm.heap.strings, template);
        return replace(vm, host, input, pattern, &replacement, all).map(sv);
    }
    if search.is_object() {
        let texts = [receiver, replace_value];
        if let Some(result) = replace_text(vm, &mut *host, search, texts, all) {
            return result;
        }
    }
    with_roots(vm, |vm| {
        vm.root_temp(receiver);
        vm.root_temp(search);
        vm.root_temp(replace_value);
        if search.is_object() {
            if all && is_regexp(vm, &mut *host, search)? {
                let message =
                    "String.prototype.replaceAll called with a non-global RegExp argument";
                require_global_flags(vm, &mut *host, search, message)?;
            }
            if let Some(result) = call_symbol_method(
                vm,
                &mut *host,
                search,
                SYMBOL_REPLACE,
                &[receiver, replace_value],
            )? {
                return Ok(result);
            }
        }
        let input = to_str(vm, &mut *host, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let search_id = to_str(vm, &mut *host, search)?;
        vm.root_temp(sv(search_id));
        let replacement = if is_callable(vm, replace_value) {
            Replacement::Function(replace_value)
        } else {
            let id = to_str(vm, &mut *host, replace_value)?;
            Replacement::template(&mut vm.heap.strings, id)
        };
        replace(vm, &mut *host, input, search_id, &replacement, all).map(sv)
    })
}

fn s_replace(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    do_replace(vm, host, this, args, false)
}

fn s_replace_all(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    do_replace(vm, host, this, args, true)
}

fn single_byte_sep(
    strings: &crate::string::StringArena,
    input: StringId,
    sep: StringId,
) -> Option<(u8, u32)> {
    let Text::Latin1(hay) = strings.text(input)? else {
        return None;
    };
    let Text::Latin1(&[needle]) = strings.text(sep)? else {
        return None;
    };
    Some((needle, hay.len() as u32))
}

/// Builds a dense string array directly, skipping `elements_from_owned`'s numeric scan.
/// Caller must allocate before creating unrooted strings so `gc_zeal` sees only live roots.
fn make_string_array(vm: &mut Vm, id: crate::value::ObjectId, parts: Vec<Value>) -> Value {
    if parts.is_empty() {
        return Value::from_object(id);
    }
    let kind = if parts.len() == 1 {
        ElementsKind::InlineValue(parts[0])
    } else {
        ElementsKind::PackedValues(parts)
    };
    let elements = vm.heap.alloc_elements(kind);
    let mut header = vm.heap.header(id);
    header.elements = Some(elements);
    vm.heap.set_header(id, &header);
    Value::from_object(id)
}

#[inline(never)]
fn finish_single_string_array(vm: &mut Vm, input: StringId, sep: StringId, lim: u32) -> Value {
    let share = mark_split_seen(vm, input, sep, lim);
    #[cfg(feature = "gc_zeal")]
    let root_base = {
        let base = vm.enter_roots();
        vm.root_temp(sv(input));
        vm.root_temp(sv(sep));
        base
    };
    let array = if share {
        let holder = alloc_shared_owner_empty(vm);
        let elements = vm.heap.alloc_elements(ElementsKind::InlineValue(sv(input)));
        let mut header = vm.heap.header(holder);
        header.elements = Some(elements);
        vm.heap.set_header(holder, &header);
        let array = alloc_shared_array(vm, holder, elements);
        insert_split(vm, input, sep, lim, holder, elements);
        array
    } else {
        let id = fresh_object(
            vm,
            ObjectKind::Array,
            SlabClass::Class0,
            ShapeId::DENSE_ARRAY,
            vm.intrinsics.array_proto,
        );
        let elements = vm.heap.alloc_elements(ElementsKind::InlineValue(sv(input)));
        let mut header = vm.heap.header(id);
        header.elements = Some(elements);
        vm.heap.set_header(id, &header);
        Value::from_object(id)
    };
    #[cfg(feature = "gc_zeal")]
    vm.exit_roots(root_base);
    array
}

#[inline(never)]
fn split_multi_byte_latin1(
    vm: &mut Vm,
    input: StringId,
    sep: StringId,
    lim: u32,
    input_len: u32,
    sep_len: u32,
) -> R<Option<Value>> {
    let starts = {
        let (hay, pat) = match vm.heap.strings.read_pair(input, sep) {
            (Text::Latin1(hay), Text::Latin1(pat)) => (hay, pat),
            _ => return Ok(None),
        };
        super::search::find_bytes_rare_starts(hay, pat, lim as usize)
    };
    if starts.is_empty() {
        vm.charge_work(u64::from(input_len) + 1)?;
        return Ok(Some(finish_single_string_array(vm, input, sep, lim)));
    }
    vm.charge_work(u64::from(input_len) + 1)?;
    let share = mark_split_seen(vm, input, sep, lim);
    #[cfg(feature = "gc_zeal")]
    let root_base = {
        let base = vm.enter_roots();
        vm.root_temp(sv(input));
        vm.root_temp(sv(sep));
        base
    };
    let holder = alloc_shared_owner_empty(vm);
    let mut parts: Vec<Value> = Vec::with_capacity((lim as usize).min(starts.len() + 1));
    let mut from = 0u32;
    for start in starts {
        parts.push(sv(vm.heap.strings.slice(input, from, start - from)));
        from = start + sep_len;
    }
    if parts.len() < lim as usize {
        parts.push(sv(vm.heap.strings.slice(input, from, input_len - from)));
    }
    vm.charge_work(parts.len() as u64)?;
    let (array, shared) = finish_split_array(vm, holder, parts, share);
    if let Some((owner, elements)) = shared {
        insert_split(vm, input, sep, lim, owner, elements);
    }
    #[cfg(feature = "gc_zeal")]
    vm.exit_roots(root_base);
    Ok(Some(array))
}

fn split_strings_fast(vm: &mut Vm, input: StringId, sep: StringId, lim: u32) -> R<Option<Value>> {
    if lim == 0 {
        let id = fresh_object(
            vm,
            ObjectKind::Array,
            SlabClass::Class0,
            ShapeId::DENSE_ARRAY,
            vm.intrinsics.array_proto,
        );
        return Ok(Some(make_string_array(vm, id, Vec::new())));
    }
    let array = split_cached(vm, input, sep, lim);
    if !array.is_empty() {
        return Ok(Some(array));
    }
    let (input_len, sep_len) = (vm.heap.strings.len(input), vm.heap.strings.len(sep));
    if sep_len > input_len {
        vm.charge_work(1)?;
        return Ok(Some(finish_single_string_array(vm, input, sep, lim)));
    }
    if sep_len >= 2 {
        return split_multi_byte_latin1(vm, input, sep, lim, input_len, sep_len);
    }
    let Some((needle, input_len)) = single_byte_sep(&vm.heap.strings, input, sep) else {
        return Ok(None);
    };
    vm.charge_work(u64::from(input_len) + 1)?;
    Ok(Some(split_single_byte_inner(vm, input, sep, needle, lim)))
}

fn split_single_byte_inner(
    vm: &mut Vm,
    input: StringId,
    sep: StringId,
    needle: u8,
    lim: u32,
) -> Value {
    let share = mark_split_seen(vm, input, sep, lim);
    #[cfg(feature = "gc_zeal")]
    let root_base = {
        let base = vm.enter_roots();
        vm.root_temp(sv(input));
        vm.root_temp(sv(sep));
        base
    };
    let holder = alloc_shared_owner_empty(vm);
    let parts = string_ops::split_flat_byte(&mut vm.heap, input, needle, lim as usize);
    let (array, shared) = finish_split_array(vm, holder, parts, share);
    if let Some((owner, elements)) = shared {
        insert_split(vm, input, sep, lim, owner, elements);
    }
    #[cfg(feature = "gc_zeal")]
    vm.exit_roots(root_base);
    array
}

#[inline(always)]
fn alloc_cached_split(vm: &mut Vm, owner: ObjectId, elements: ElementsId) -> Value {
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap
            .alloc_shared_class0(owner, elements, vm.intrinsics.array_proto)
    }
    #[cfg(feature = "gc_zeal")]
    {
        alloc_shared_array(vm, owner, elements)
    }
}

/// Direct `run_map` entry for `String.prototype.split` on plain string receivers.
/// Reads the caller's window once and returns `Value::EMPTY` on zero limit or miss.
#[inline(never)]
pub(crate) fn split_shortcut_window(vm: &mut Vm, window: usize, argc: u8) -> Value {
    if argc == 0 {
        return Value::EMPTY;
    }
    let (this, first, lim) = if argc == 1 {
        let Some(&[this, first]) = vm.regs.get(window + 1..window + 3) else {
            return Value::EMPTY;
        };
        (this, first, u32::MAX)
    } else {
        let Some(&[this, first, second]) = vm.regs.get(window + 1..window + 4) else {
            return Value::EMPTY;
        };
        let lim = if second.is_undefined() {
            u32::MAX
        } else {
            let Some(int) = second.as_i32() else {
                return Value::EMPTY;
            };
            int as u32
        };
        if lim == 0 {
            return Value::EMPTY;
        }
        (this, first, lim)
    };
    let (Some(input), Some(sep)) = (this.as_string(), first.as_string()) else {
        return Value::EMPTY;
    };
    if let Some((owner, elements)) = find_split(vm, input, sep, lim) {
        return alloc_cached_split(vm, owner, elements);
    }
    split_shortcut_miss(vm, input, sep, lim)
}

/// Serves uncached single-byte ASCII splits directly from the call shortcut.
/// Ropes, UTF-16 inputs, and multi-byte or non-ASCII separators return `Value::EMPTY`.
#[inline(never)]
fn split_shortcut_miss(vm: &mut Vm, input: StringId, sep: StringId, lim: u32) -> Value {
    if sep.is_gc_managed() || sep.0 == 0 {
        return Value::EMPTY;
    }
    let needle = (sep.0 - 1) as u8;
    let Some(Text::Latin1(hay)) = vm.heap.strings.text(input) else {
        return Value::EMPTY;
    };
    let hay_len = hay.len() as u32;
    if vm.fuel != u64::MAX && !vm.try_charge_work(hay_len.saturating_add(1)) {
        return Value::EMPTY;
    }
    if hay_len == 0 {
        return finish_single_string_array(vm, input, sep, lim);
    }
    split_single_byte_inner(vm, input, sep, needle, lim)
}

/// Shared by `split_strings_fast` and `call_known_slot` so `wasm-opt` keeps it out of line.
/// Returns `Value::EMPTY` on miss so callers avoid an `sret` shadow-stack frame.
#[inline(never)]
fn split_cached(vm: &mut Vm, input: StringId, sep: StringId, lim: u32) -> Value {
    let Some((owner, elements)) = find_split(vm, input, sep, lim) else {
        return Value::EMPTY;
    };
    alloc_cached_split(vm, owner, elements)
}

fn s_split(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = require_coercible(this)?;
    let separator = arg(args, 0);
    let limit = arg(args, 1);
    if let (Some(input), Some(sep)) = (receiver.as_string(), separator.as_string())
        && (limit.is_undefined() || limit.as_i32().is_some())
    {
        let lim = limit.as_i32().map_or(u32::MAX, |n| n as u32);
        if let Some(array) = split_strings_fast(vm, input, sep, lim)? {
            return Ok(array);
        }
    }
    if separator.is_object()
        && let Some(result) = split_text(vm, separator, receiver, limit)
    {
        return result;
    }
    with_roots(vm, |vm| {
        vm.root_temp(receiver);
        vm.root_temp(separator);
        vm.root_temp(limit);
        if separator.is_object()
            && let Some(result) =
                call_symbol_method(vm, &mut *host, separator, SYMBOL_SPLIT, &[receiver, limit])?
        {
            return Ok(result);
        }
        let input = to_str(vm, host, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let lim = if limit.is_undefined() {
            u32::MAX
        } else {
            crate::vm::ops::to_int32_with_host(vm, host, limit)? as u32
        };
        let separator_id = to_str(vm, host, separator)?;
        vm.root_temp(sv(separator_id));
        if lim == 0 {
            return make_array_owned(vm, Vec::new());
        }
        if separator.is_undefined() {
            return make_array_owned(vm, vec![input_value]);
        }
        let cacheable = limit.is_undefined() || limit.as_i32().is_some();
        if cacheable {
            let array = split_cached(vm, input, separator_id, lim);
            if !array.is_empty() {
                return Ok(array);
            }
        }
        vm.charge_work(u64::from(vm.heap.strings.len(input)))?;
        let share = cacheable && mark_split_seen(vm, input, separator_id, lim);
        let holder = alloc_shared_owner_empty(vm);
        let parts = string_ops::split_str(&mut vm.heap, input, Some(separator_id), lim as usize);
        vm.charge_work(parts.len() as u64)?;
        let (array, shared) = finish_split_array(vm, holder, parts, share);
        if let Some((owner, elements)) = shared {
            insert_split(vm, input, separator_id, lim, owner, elements);
        }
        Ok(array)
    })
}

type UriOp = fn(&mut Heap, StringId) -> Result<StringId, JsError>;

pub(super) fn uri_global_call(
    vm: &mut Vm,
    host: Host<'_>,
    args: &[Value],
    name: &'static str,
    op: UriOp,
) -> R<Value> {
    let id = to_str(vm, host, arg(args, 0))?;
    vm.charge_work(u64::from(vm.heap.strings.len(id)))?;
    #[cfg(feature = "local-uri")]
    {
        let _ = name;
        Ok(Value::from_string(op(&mut vm.heap, id)?))
    }
    #[cfg(not(feature = "local-uri"))]
    {
        let _ = op;
        let call_args = [Value::from_string(id)];
        host.host_call_builtin(vm, "globalThis", name, Value::UNDEFINED, &call_args)
            .unwrap_or_else(|| Err(err(ErrorKind::TypeError, "URI functions require a host")))
    }
}

#[cfg(not(feature = "local-uri"))]
pub(super) fn uri_host_name(path: &str) -> &'static str {
    match path.rsplit("::").next().unwrap_or(path).trim() {
        "encode_uri_id" => "encodeURI",
        "encode_uri_component_id" => "encodeURIComponent",
        "decode_uri_id" => "decodeURI",
        "decode_uri_component_id" => "decodeURIComponent",
        "escape_id" => "escape",
        _ => "unescape",
    }
}

macro_rules! uri_global {
    ($name:ident, $func:path) => {
        fn $name(vm: &mut Vm, host: Host<'_>, _t: Value, args: &[Value]) -> R<Value> {
            #[cfg(feature = "local-uri")]
            let name = "";
            #[cfg(not(feature = "local-uri"))]
            let name = crate::builtins::string::extra::uri_host_name(stringify!($func));
            crate::builtins::string::extra::uri_global_call(vm, host, args, name, $func)
        }
    };
}
pub(super) use uri_global;

uri_global!(g_encode_uri, uri::encode_uri_id);
uri_global!(g_encode_comp, uri::encode_uri_component_id);
uri_global!(g_decode_uri, uri::decode_uri_id);
uri_global!(g_decode_comp, uri::decode_uri_component_id);

#[optimize(size)]
pub(super) fn install_extra(vm: &mut Vm, host: Host<'_>, proto: Value) {
    let methods: &[(&str, NativeFnPtr)] = &[
        ("match", s_match),
        ("matchAll", s_match_all),
        ("replace", s_replace),
        ("replaceAll", s_replace_all),
        ("search", s_search),
        ("split", s_split),
    ];
    for &(name, func) in methods {
        method(vm, host, proto, name, func);
    }
    let proto_id = proto.as_object();
    if let Some(id) = proto_id {
        let atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let name_atom = vm.atoms.intern("[Symbol.iterator]");
        let native = vm.register_native(name_atom, s_iter);
        set_function_meta(vm, native, "[Symbol.iterator]", 0);
        if let Some(fn_id) = native.as_object() {
            let mut header = vm.heap.header(fn_id);
            header.flags = (header.flags & !FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE;
            vm.heap.set_header(fn_id, &header);
        }
        let _ = define_data(vm, id, atom, native, METHOD_FLAGS);
    }
    let iterator_proto = get_global(vm, "Iterator")
        .and_then(|value| crate::vm::get_property(vm, host, value, Atom::PROTOTYPE).ok())
        .and_then(Value::as_object);
    let string_iter_proto = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        iterator_proto,
    );
    let string_iter_proto_value = Value::from_object(string_iter_proto);
    vm.root_temp(string_iter_proto_value);
    method(vm, host, string_iter_proto_value, "next", s_iter_next);
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag_value = sval(vm, "String Iterator");
    let _ = define_data(
        vm,
        string_iter_proto,
        tag_atom,
        tag_value,
        PropertyFlags::CONFIGURABLE,
    );
    if let Some(id) = proto_id {
        let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let orig_fn = own_entry(vm, id, iter_atom).map(|entry| entry.value);
        let orig_next = own_entry(vm, string_iter_proto, Atom::NEXT).map(|entry| entry.value);
        if let (Some(orig_fn), Some(orig_next)) = (orig_fn, orig_next) {
            vm.root_temp(orig_fn);
            vm.root_temp(orig_next);
            let atom = vm.atoms.intern("__ks_string_iter_fn");
            vm.declare_global(atom, orig_fn, true);
            let atom = vm.atoms.intern("__ks_string_iter_next");
            vm.declare_global(atom, orig_next, true);
        }
    }
    vm.declare_global(Atom::STRING_ITER_PROTO, string_iter_proto_value, true);
    let _ = global_fn(vm, "encodeURI", g_encode_uri);
    let _ = global_fn(vm, "encodeURIComponent", g_encode_comp);
    let _ = global_fn(vm, "decodeURI", g_decode_uri);
    let _ = global_fn(vm, "decodeURIComponent", g_decode_comp);
    #[cfg(feature = "intl")]
    collator::install(vm, host, proto);
}

#[cfg(test)]
#[path = "extra_tests.rs"]
mod tests;
