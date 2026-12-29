// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp-aware string methods, string iterators, Annex B HTML, and URI globals.

#[cfg(feature = "intl")]
#[rustfmt::skip]
#[path = "../intl/collator.rs"]
pub(crate) mod collator;

use crate::atom::Atom;
use crate::builtins::object::{define_data, get_global, own_entry, set_function_meta};
use crate::builtins::proxy::is_callable_value as is_callable;
use crate::builtins::regexp::{
    is_regexp, match_all_text, match_text, replace_text, search_text, split_text,
};
use crate::builtins::symbol::{
    SYMBOL_MATCH, SYMBOL_MATCH_ALL, SYMBOL_REPLACE, SYMBOL_SEARCH, SYMBOL_SPLIT,
};
use crate::builtins::uri;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_CTOR, Heap, ObjectKind, SlabClass};
use crate::shape::PropertyFlags;
use crate::vm::{NativeFnPtr, Vm};

use super::string_ops;
use super::{SYMBOL_ITERATOR, require_coercible};
use crate::builtins::{
    Host, R, arg, err, fresh_object, global_fn, make_array_owned, method, sval, to_str, with_roots,
};

const METHOD_FLAGS: PropertyFlags =
    PropertyFlags(PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0);

fn sv(id: StringId) -> Value {
    Value::from_string(id)
}

fn symbol_property(vm: &mut Vm, host: Host<'_>, target: Value, symbol: SymbolId) -> R<Value> {
    let key = Atom::from_symbol(symbol);
    crate::vm::get_property(vm, host, target, key)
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

/// The well-known-symbol protocol shared by `match`, `matchAll`, and `search`.
enum SymbolOp {
    Match,
    MatchAll,
    Search,
}

fn symbol_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], op: SymbolOp) -> R<Value> {
    let (symbol, create_flags, global_check, missing) = match op {
        SymbolOp::Match => (SYMBOL_MATCH, None, None, "RegExp @@match is not a function"),
        SymbolOp::MatchAll => (
            SYMBOL_MATCH_ALL,
            Some("g"),
            Some("String.prototype.matchAll called with a non-global RegExp argument"),
            "RegExp @@matchAll is not a function",
        ),
        SymbolOp::Search => (
            SYMBOL_SEARCH,
            None,
            None,
            "RegExp @@search is not a function",
        ),
    };
    let receiver = require_coercible(this)?;
    let regexp = arg(args, 0);
        let fast = match op {
            SymbolOp::Match => match_text(vm, &mut *host, regexp, receiver),
            SymbolOp::MatchAll => match_all_text(vm, regexp, receiver),
            SymbolOp::Search => search_text(vm, regexp, receiver),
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
    symbol_call(vm, host, this, args, SymbolOp::Search)
}

fn s_match_all(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    symbol_call(vm, host, this, args, SymbolOp::MatchAll)
}

fn s_iter(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let receiver = require_coercible(this)?;
    let input = to_str(vm, host, receiver)?;
    let proto = vm
        .hidden_global(Atom::STRING_ITER_PROTO)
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
        let _ = define_data(vm, id, Atom::STRING_ITER_INDEX, Value::from_i32(0), flags);
        Ok(object)
    })
}

fn s_iter_next(vm: &mut Vm, _host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "bad iterator receiver"));
    };
    let target = own_entry(vm, id, Atom::STRING_ITER_TARGET)
        .filter(|entry| !entry.flags.is_accessor())
        .ok_or_else(|| err(ErrorKind::TypeError, "bad iterator receiver"))?
        .value;
    let input = target
        .as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid String iterator"))?;
    let index_value = own_entry(vm, id, Atom::STRING_ITER_INDEX)
        .filter(|entry| !entry.flags.is_accessor())
        .ok_or_else(|| err(ErrorKind::TypeError, "bad iterator receiver"))?
        .value;
    let index = match index_value.as_i32() {
        Some(index) => index.max(0) as u32,
        None => index_value
            .as_f64()
            .map_or(0, |number| number.max(0.0).min(f64::from(u32::MAX)) as u32),
    };
    let Some((piece_id, next)) = vm.heap.strings.next_code_point(input, index) else {
    };
    let piece = sv(piece_id);
    with_roots(vm, |vm| {
        vm.root_temp(piece);
        define_data(
            vm,
            id,
            Atom::STRING_ITER_INDEX,
            Value::from_u32(next),
            PropertyFlags::WRITABLE,
        )?;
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
            Replacement::Function(replace_value)
        } else {
            let id = to_str(vm, &mut *host, replace_value)?;
        };
    })
}

fn s_replace(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    do_replace(vm, host, this, args, false)
}

fn s_replace_all(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    do_replace(vm, host, this, args, true)
}

    let target = (lim as usize).min(starts.len().saturating_add(1));
    let mut parts = string_ops::BudgetedArrayBuilder::with_capacity(target, lim as usize)?;
    let mut from = 0u32;
    for start in starts {
        parts.push(sv(vm.heap.strings.slice(input, from, start - from)))?;
        from = start + sep_len;
    }
    if parts.len() < lim as usize {
        parts.push(sv(vm.heap.strings.slice(input, from, input_len - from)))?;
    }
    let parts = parts.into_vec();
    vm.charge_work(parts.len() as u64)?;
        return make_array_owned(vm, Vec::new()).map(Some);
    let cached = split_cached(vm, input, sep, lim);
    if !cached.is_empty() {
        return cached;
fn s_split(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = require_coercible(this)?;
    let separator = arg(args, 0);
    let limit = arg(args, 1);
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
        };
        let separator_id = to_str(vm, host, separator)?;
        if lim == 0 {
            return make_array_owned(vm, Vec::new());
        }
        if separator.is_undefined() {
            return make_array_owned(vm, vec![input_value]);
        }
        let holder = alloc_shared_owner_empty(vm);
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

macro_rules! uri_global {
    ($name:ident, $func:path, $host_name:literal) => {
        fn $name(vm: &mut Vm, host: Host<'_>, _t: Value, args: &[Value]) -> R<Value> {
            crate::builtins::string::extra::uri_global_call(vm, host, args, $host_name, $func)
        }
    };
}
pub(super) use uri_global;

uri_global!(g_encode_uri, uri::encode_uri_id, "encodeURI");
uri_global!(
    g_encode_comp,
    uri::encode_uri_component_id,
    "encodeURIComponent"
);
uri_global!(g_decode_uri, uri::decode_uri_id, "decodeURI");
uri_global!(
    g_decode_comp,
    uri::decode_uri_component_id,
    "decodeURIComponent"
);

#[optimize(size)]
#[inline(never)]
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
            vm.declare_hidden(atom, orig_fn);
            let atom = vm.atoms.intern("__ks_string_iter_next");
            vm.declare_hidden(atom, orig_next);
        }
    }
    vm.declare_hidden(Atom::STRING_ITER_PROTO, string_iter_proto_value);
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
