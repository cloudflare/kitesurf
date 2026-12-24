// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp-aware string methods, string iterators, Annex B HTML, and URI globals.

#[rustfmt::skip]
#[path = "../intl/collator.rs"]
mod collator;

use crate::atom::Atom;
use crate::builtins::object::{define_data, set_function_meta};
use crate::builtins::proxy::is_callable_value as is_callable;
use crate::builtins::regexp::{match_text, replace_text, search_text, split_text};
use crate::builtins::symbol::{
    SYMBOL_MATCH, SYMBOL_MATCH_ALL, SYMBOL_REPLACE, SYMBOL_SEARCH, SYMBOL_SPLIT,
};
use crate::builtins::uri;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_CTOR, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::string::Text;
use crate::value::{ShapeId, StringId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm};

use super::replace::{Replacement, replace, replace_first};
use super::string_ops;
use super::SYMBOL_ITERATOR;
use crate::builtins::shared::{alloc_shared_array, alloc_shared_owner_empty};
use crate::builtins::{
    R, arg, err, fresh_object, global_fn, make_array_owned, method, to_bool, to_num, to_str,
    with_roots,
};
use crate::vm::name_lists::{find_split, insert_split};

const METHOD_FLAGS: PropertyFlags =
    PropertyFlags(PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0);

fn sv(id: StringId) -> Value {
    Value::from_string(id)
}

fn vnum(n: u32) -> Value {
    Value::from_number(f64::from(n))
}

fn terr(msg: &str) -> JsError {
    err(ErrorKind::TypeError, msg)
}

fn require_coercible(this: Value) -> R<Value> {
    if this.is_nullish() {
        return Err(terr("String method called on null or undefined"));
    }
    Ok(this)
}

fn fget(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, name: &str) -> R<Value> {
    let atom = vm.atoms.intern(name);
    crate::vm::get_property(vm, host, target, atom)
}

fn symbol_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    symbol: SymbolId,
) -> R<Value> {
    let key = Atom::from_symbol(symbol);
    crate::vm::get_property(vm, host, target, key)
}

fn get_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    symbol: SymbolId,
) -> R<Value> {
    let method = symbol_property(vm, host, target, symbol)?;
    if method.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !is_callable(vm, method) {
        return Err(terr("Symbol method is not a function"));
    }
    Ok(method)
}

pub(super) fn is_regexp(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<bool> {
    let Some(id) = value.as_object() else {
        return Ok(false);
    };
    let matcher = symbol_property(vm, host, value, SYMBOL_MATCH)?;
    if !matcher.is_nullish() {
        return Ok(to_bool(vm, matcher));
    }
    Ok(vm.heap.kind_of(id) == ObjectKind::RegExp)
}

fn regexp_create(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pattern: Value,
    flags: Value,
) -> R<Value> {
    let atom = vm.atoms.intern("RegExp");
    let ctor = vm
        .global_binding(atom)
        .map(|binding| binding.value)
        .ok_or_else(|| terr("RegExp constructor is missing"))?;
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        vm.root_temp(pattern);
        vm.root_temp(flags);
        let pattern = if pattern.is_undefined() {
            pattern
        } else {
            let id = to_str(vm, host, pattern)?;
            let value = sv(id);
            vm.root_temp(value);
            value
        };
        crate::vm::construct_value_inner(vm, host, ctor, &[pattern, flags])
    })
}

fn call_symbol_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    symbol: SymbolId,
    args: &[Value],
) -> R<Option<Value>> {
    let method = get_method(vm, host, target, symbol)?;
    if method.is_undefined() {
        return Ok(None);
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

fn s_match(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = require_coercible(this)?;
    let regexp = arg(args, 0);
    if regexp.is_object()
        && let Some(result) = match_text(vm, &mut *host, regexp, receiver)
    {
        return result;
    }
    with_roots(vm, |vm| {
        vm.root_temp(receiver);
        vm.root_temp(regexp);
        if regexp.is_object()
            && let Some(result) =
                call_symbol_method(vm, &mut *host, regexp, SYMBOL_MATCH, &[receiver])?
        {
            return Ok(result);
        }
        let input = to_str(vm, &mut *host, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let rx = regexp_create(vm, &mut *host, regexp, Value::UNDEFINED)?;
        vm.root_temp(rx);
        match call_symbol_method(vm, &mut *host, rx, SYMBOL_MATCH, &[input_value])? {
            Some(result) => Ok(result),
            None => Err(terr("RegExp @@match is not a function")),
        }
    })
}

fn s_search(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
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
            None => Err(terr("RegExp @@search is not a function")),
        }
    })
}

fn define_symbol_method(
    vm: &mut Vm,
    id: crate::value::ObjectId,
    symbol: SymbolId,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) {
    let atom = Atom::from_symbol(symbol);
    let name_atom = vm.atoms.intern(name);
    let native = vm.register_native(name_atom, func);
    set_function_meta(vm, native, name, length);
    if let Some(fn_id) = native.as_object() {
        let mut header = vm.heap.header(fn_id);
        header.flags = (header.flags & !FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(fn_id, &header);
    }
    let _ = define_data(vm, id, atom, native, METHOD_FLAGS);
}

fn sym_method(
    vm: &mut Vm,
    target: Value,
    symbol: SymbolId,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) {
    if let Some(id) = target.as_object() {
        define_symbol_method(vm, id, symbol, name, func, length);
    }
}

fn to_index(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u32> {
    Ok(to_num(vm, host, value)?.max(0.0).min(f64::from(u32::MAX)) as u32)
}

fn s_iter(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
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
        let _ = define_data(vm, id, Atom::STRING_ITER_INDEX, vnum(0), flags);
        Ok(object)
    })
}

fn s_iter_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(terr("bad iterator receiver"));
    };
    let target = crate::builtins::object::own_entry(vm, id, Atom::STRING_ITER_TARGET)
        .ok_or_else(|| terr("bad iterator receiver"))?
        .value;
    let input = target
        .as_string()
        .ok_or_else(|| terr("invalid String iterator"))?;
    let index_value = crate::builtins::object::own_entry(vm, id, Atom::STRING_ITER_INDEX)
        .ok_or_else(|| terr("bad iterator receiver"))?
        .value;
    let index = to_index(vm, host, index_value)?;
    let Some((id, next)) = vm.heap.strings.next_code_point(input, index) else {
        return crate::vm::make_iter_result(vm, Value::UNDEFINED, true);
    };
    let piece = sv(id);
    with_roots(vm, |vm| {
        vm.root_temp(piece);
        let index = Atom::STRING_ITER_INDEX;
        crate::vm::set_property(vm, host, this, index, vnum(next), false)?;
        crate::vm::make_iter_result(vm, piece, false)
    })
}

fn require_global_flags(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, regexp: Value) -> R<()> {
    let flags = fget(vm, host, regexp, "flags")?;
    if flags.is_nullish() {
        return Err(terr("flags is not coercible"));
    }
    let flags_id = to_str(vm, host, flags)?;
    if !vm
        .heap
        .strings
        .code_units(flags_id)
        .contains(&u16::from(b'g'))
    {
        return Err(terr(
            "String.prototype.matchAll called with a non-global RegExp argument",
        ));
    }
    Ok(())
}

fn call_match_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    input: Value,
) -> R<Value> {
    let method = get_method(vm, host, target, SYMBOL_MATCH_ALL)?;
    if method.is_undefined() {
        return Err(terr("RegExp @@matchAll is not a function"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(method);
        vm.root_temp(input);
        vm.call_value(method, target, &[input], &mut *host)
    })
}

fn s_match_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = require_coercible(this)?;
    let regexp = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(receiver);
        vm.root_temp(regexp);
        if regexp.is_object() {
            if is_regexp(vm, &mut *host, regexp)? {
                require_global_flags(vm, &mut *host, regexp)?;
            }
            let matcher = get_method(vm, &mut *host, regexp, SYMBOL_MATCH_ALL)?;
            if !matcher.is_undefined() {
                vm.root_temp(matcher);
                return vm.call_value(matcher, regexp, &[receiver], &mut *host);
            }
        }
        let input = to_str(vm, &mut *host, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let flags = sv(vm.heap.strings.intern_latin1(b"g"));
        let rx = regexp_create(vm, &mut *host, regexp, flags)?;
        vm.root_temp(rx);
        call_match_all(vm, &mut *host, rx, input_value)
    })
}

fn do_replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    all: bool,
) -> R<Value> {
    let receiver = require_coercible(this)?;
    let search = arg(args, 0);
    let replace_value = arg(args, 1);
    if let (Some(input), Some(pattern), Some(template)) = (
        receiver.as_string(),
        search.as_string(),
        replace_value.as_string(),
    ) {
        let short = if all {
            None
        } else {
            replace_first(&mut vm.heap.strings, [input, pattern, template])
        };
        if let Some((result, work)) = short {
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
                let flags = fget(vm, &mut *host, search, "flags")?;
                if flags.is_nullish() {
                    return Err(terr("flags is not coercible"));
                }
                vm.root_temp(flags);
                let flags_id = to_str(vm, &mut *host, flags)?;
                if !vm
                    .heap
                    .strings
                    .code_units(flags_id)
                    .contains(&u16::from(b'g'))
                {
                    return Err(terr(
                        "String.prototype.replaceAll called with a non-global RegExp argument",
                    ));
                }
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

fn s_replace(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    do_replace(vm, host, this, args, false)
}

fn s_replace_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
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
    let kind = if parts.is_empty() {
        ElementsKind::Empty
    } else {
        ElementsKind::PackedValues(parts)
    };
    let elements = vm.heap.alloc_elements(kind);
    let mut header = vm.heap.header(id);
    header.elements = Some(elements);
    vm.heap.set_header(id, &header);
    Value::from_object(id)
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
    if let Some(array) = split_cached(vm, input, sep, lim) {
        return Ok(Some(array));
    }
    let Some((needle, input_len)) = single_byte_sep(&vm.heap.strings, input, sep) else {
        return Ok(None);
    };
    vm.charge_work(u64::from(input_len) + 1)?;
    let owner = alloc_shared_owner_empty(vm);
    let parts = string_ops::split_flat_byte(&mut vm.heap, input, needle, lim as usize);
    let non_empty = !parts.is_empty();
    let elements = vm.heap.alloc_elements(ElementsKind::PackedValues(parts));
    let mut header = vm.heap.header(owner);
    header.elements = Some(elements);
    vm.heap.set_header(owner, &header);
    let array = alloc_shared_array(vm, owner, elements);
    if non_empty {
        insert_split(vm, input, sep, lim, owner, elements);
    }
    Ok(Some(array))
}

/// Returns a copy-on-write array for a cached string split, or `None` on miss.
/// Shared by `split_strings_fast` and `call_known` so `wasm-opt` keeps it out of `call_known`.
#[inline(never)]
pub(crate) fn split_cached(vm: &mut Vm, input: StringId, sep: StringId, lim: u32) -> Option<Value> {
    let (owner, elements) = find_split(vm, input, sep, lim)?;
    Some(alloc_shared_array(vm, owner, elements))
}

fn s_split(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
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
        if lim == 0 {
            return make_array_owned(vm, Vec::new());
        }
        if separator.is_undefined() {
            return make_array_owned(vm, vec![input_value]);
        }
        let cacheable = limit.is_undefined() || limit.as_i32().is_some();
        if cacheable && let Some(array) = split_cached(vm, input, separator_id, lim) {
            return Ok(array);
        }
        vm.charge_work(u64::from(vm.heap.strings.len(input)))?;
        let owner = cacheable.then(|| alloc_shared_owner_empty(vm));
        let parts = string_ops::split_str(&mut vm.heap, input, Some(separator_id), lim as usize);
        vm.charge_work(parts.len() as u64)?;
        if let Some(owner) = owner {
            let non_empty = !parts.is_empty();
            let elements = vm.heap.alloc_elements(ElementsKind::PackedValues(parts));
            let mut header = vm.heap.header(owner);
            header.elements = Some(elements);
            vm.heap.set_header(owner, &header);
            let array = alloc_shared_array(vm, owner, elements);
            if non_empty {
                insert_split(vm, input, separator_id, lim, owner, elements);
            }
            return Ok(array);
        }
        make_array_owned(vm, parts)
    })
}

macro_rules! uri_global {
    ($name:ident, $func:path) => {
        fn $name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _t: Value, args: &[Value]) -> R<Value> {
            let id = to_str(vm, host, arg(args, 0))?;
            let result = $func(&mut vm.heap, id)?;
            Ok(Value::from_string(result))
        }
    };
}

uri_global!(g_encode_uri, uri::encode_uri_id);
uri_global!(g_encode_comp, uri::encode_uri_component_id);
uri_global!(g_decode_uri, uri::decode_uri_id);
uri_global!(g_decode_comp, uri::decode_uri_component_id);

pub(super) fn install_extra(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: Value) {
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
    sym_method(vm, proto, SYMBOL_ITERATOR, "[Symbol.iterator]", s_iter, 0);
    let prototype_atom = crate::atom::Atom::PROTOTYPE;
    let iterator_proto = crate::builtins::object::get_global(vm, "Iterator")
        .and_then(|value| crate::vm::get_property(vm, host, value, prototype_atom).ok())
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
    let tag_value = crate::builtins::sval(vm, "String Iterator");
    let _ = define_data(
        vm,
        string_iter_proto,
        tag_atom,
        tag_value,
        PropertyFlags::CONFIGURABLE,
    );
    if let Some(proto_id) = proto.as_object() {
        let next_atom = crate::atom::Atom::NEXT;
        let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let orig_fn =
            crate::builtins::object::own_entry(vm, proto_id, iter_atom).map(|entry| entry.value);
        let orig_next = crate::builtins::object::own_entry(vm, string_iter_proto, next_atom)
            .map(|entry| entry.value);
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
    collator::install(vm, host, proto);
}

#[cfg(test)]
#[path = "extra_tests.rs"]
mod tests;
