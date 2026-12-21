// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp-aware string methods, string iterators, Annex B HTML, and URI globals.

#[rustfmt::skip]
#[path = "../intl/collator.rs"]
mod collator;

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use crate::atom::Atom;
use crate::builtins::object::{define_data, set_function_meta};
use crate::builtins::proxy::is_callable_value as is_callable;
use crate::builtins::regexp_cache::{
    CompiledRegExp, RegExpCache, RegExpMatch, advance_string_index as advance,
    escape_regexp_pattern_units as escape_pat,
};
use crate::builtins::symbol::{
    SYMBOL_MATCH, SYMBOL_MATCH_ALL, SYMBOL_REPLACE, SYMBOL_SEARCH, SYMBOL_SPLIT,
};
use crate::builtins::uri;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CTOR, Heap, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::parser::RegExpFlags;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, StringId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm};

use super::string_ops;
use super::SYMBOL_ITERATOR;
use crate::builtins::{
    FALSE, R, TRUE, arg, err, fresh_object, global_fn, make_array_owned, method, set_prop, to_bool,
    to_num, to_str, to_str_with_host, with_roots,
};

const TARGET: &str = "\u{0}ksStringTarget";
const INDEX: &str = "\u{0}ksStringIndex";

const UNICODE_MASK: u16 = RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS;
const METHOD_FLAGS: PropertyFlags =
    PropertyFlags(PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0);

thread_local! {
    static REGEX_CACHE: RefCell<RegExpCache> = RefCell::new(RegExpCache::new());
}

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

#[derive(Clone, Copy)]
struct RegexArg {
    source: StringId,
    flags: RegExpFlags,
}

fn rarg(source: StringId, flags: RegExpFlags) -> RegexArg {
    RegexArg { source, flags }
}

fn compile_re(units: &[u16], flags: RegExpFlags) -> R<Rc<CompiledRegExp>> {
    REGEX_CACHE.with(|cache| cache.borrow_mut().compile(units, flags))
}

fn exec_at(vm: &mut Vm, arg: &RegexArg, input: StringId, start: u32) -> R<Option<RegExpMatch>> {
    let compiled = compile_re(&vm.heap.strings.code_units(arg.source), arg.flags)?;
    Ok(compiled.exec_heap(&mut vm.heap, input, start))
}

fn fget(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, name: &str) -> R<Value> {
    let atom = vm.atoms.intern(name);
    crate::vm::get_property(vm, host, target, atom)
}

fn fset(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, t: Value, n: &str, v: Value) -> R<()> {
    let atom = vm.atoms.intern(n);
    crate::vm::set_property(vm, host, t, atom, v, false)?;
    Ok(())
}

fn slice_range(heap: &mut Heap, input: StringId, range: &Range<u32>) -> Value {
    if range.start >= range.end {
        return sv(StringId::EMPTY);
    }
    sv(heap
        .strings
        .slice(input, range.start, range.end - range.start))
}

fn blank(vm: &mut Vm) -> Value {
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    Value::from_object(id)
}

fn named_groups_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    matched: &RegExpMatch,
) -> R<Value> {
    if matched.named_groups.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            None,
        );
        let groups = Value::from_object(id);
        vm.root_temp(groups);
        for (name, capture) in matched.named_groups.iter() {
            let range = matched.group_range(*capture as usize);
            let value = range.map_or(Value::UNDEFINED, |r| slice_range(&mut vm.heap, input, &r));
            set_prop(vm, &mut *host, groups, name, value);
        }
        Ok(groups)
    })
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
    with_roots(vm, |vm| {
        vm.root_temp(receiver);
        vm.root_temp(regexp);
        if regexp.is_object()
            && let Some(result) =
                call_symbol_method(vm, &mut *host, regexp, SYMBOL_MATCH, &[receiver])?
        {
            return Ok(result);
        }
        let input = to_str(vm, receiver)?;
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
    with_roots(vm, |vm| {
        vm.root_temp(receiver);
        vm.root_temp(regexp);
        if regexp.is_object()
            && let Some(result) =
                call_symbol_method(vm, &mut *host, regexp, SYMBOL_SEARCH, &[receiver])?
        {
            return Ok(result);
        }
        let input = to_str(vm, receiver)?;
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

fn iter_result(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, done: bool) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let object = blank(vm);
        vm.root_temp(object);
        set_prop(vm, &mut *host, object, "value", value);
        set_prop(
            vm,
            &mut *host,
            object,
            "done",
            if done { TRUE } else { FALSE },
        );
        Ok(object)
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

fn iterator_identity(
    _vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(this)
}

fn add_iterator_symbol(vm: &mut Vm, target: Value) {
    if let Some(id) = target.as_object() {
        define_symbol_method(
            vm,
            id,
            SYMBOL_ITERATOR,
            "[Symbol.iterator]",
            iterator_identity,
            0,
        );
    }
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

fn to_index(vm: &mut Vm, value: Value) -> R<u32> {
    Ok(to_num(vm, value)?.max(0.0).min(f64::from(u32::MAX)) as u32)
}

fn s_iter(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let receiver = require_coercible(this)?;
    let input = to_str(vm, receiver)?;
    let slot_atom = vm.atoms.intern("__ks_string_iter_proto");
    let proto = vm
        .global_binding(slot_atom)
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
        let target_atom = vm.atoms.intern(TARGET);
        let _ = define_data(vm, id, target_atom, sv(input), PropertyFlags::WRITABLE);
        let index_atom = vm.atoms.intern(INDEX);
        let _ = define_data(vm, id, index_atom, vnum(0), PropertyFlags::WRITABLE);
        Ok(object)
    })
}

fn s_iter_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(terr("bad iterator receiver"));
    };
    let target_atom = vm.atoms.intern(TARGET);
    let target = crate::builtins::object::own_entry(vm, id, target_atom)
        .ok_or_else(|| terr("bad iterator receiver"))?
        .value;
    let input = target
        .as_string()
        .ok_or_else(|| terr("invalid String iterator"))?;
    let index_atom = vm.atoms.intern(INDEX);
    let index_value = crate::builtins::object::own_entry(vm, id, index_atom)
        .ok_or_else(|| terr("bad iterator receiver"))?
        .value;
    let index = to_index(vm, index_value)?;
    let Some((id, next)) = vm.heap.strings.next_code_point(input, index) else {
        return iter_result(vm, host, Value::UNDEFINED, true);
    };
    let piece = sv(id);
    with_roots(vm, |vm| {
        vm.root_temp(piece);
        let h = &mut *host;
        fset(vm, h, this, INDEX, vnum(next))?;
        iter_result(vm, h, piece, false)
    })
}

fn require_global_flags(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, regexp: Value) -> R<()> {
    let flags = fget(vm, host, regexp, "flags")?;
    if flags.is_nullish() {
        return Err(terr("flags is not coercible"));
    }
    let flags_id = to_str(vm, flags)?;
    if !vm
        .heap
        .strings
        .code_units(flags_id)
        .contains(&u16::from(b'g'))
    {
        return Err(terr("matchAll requires a global RegExp"));
    }
    Ok(())
}

fn is_builtin_match_all(vm: &mut Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    let name = vm.atoms.intern("[Symbol.matchAll]");
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| native.name == name)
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
    let builtin = is_builtin_match_all(vm, method);
    let result = with_roots(vm, |vm| {
        vm.root_temp(method);
        vm.root_temp(input);
        vm.call_value(method, target, &[input], &mut *host)
    })?;
    if builtin && result.is_object() {
        add_iterator_symbol(vm, result);
    }
    Ok(result)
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
                let builtin = is_builtin_match_all(vm, matcher);
                let result = {
                    vm.root_temp(matcher);
                    vm.call_value(matcher, regexp, &[receiver], &mut *host)?
                };
                if builtin && result.is_object() {
                    add_iterator_symbol(vm, result);
                }
                return Ok(result);
            }
        }
        let input = to_str(vm, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let flags = sv(vm.heap.strings.intern_latin1(b"g"));
        let rx = regexp_create(vm, &mut *host, regexp, flags)?;
        vm.root_temp(rx);
        call_match_all(vm, &mut *host, rx, input_value)
    })
}

enum Replacement {
    Function(Value),
    Template(Vec<u16>),
}

fn push_range(out: &mut Vec<u16>, input: &[u16], range: &Range<u32>) {
    let start = (range.start as usize).min(input.len());
    let end = (range.end as usize).min(input.len());
    if start < end {
        out.extend_from_slice(&input[start..end]);
    }
}

fn expand_tmpl(template: &[u16], input: &[u16], matched: &RegExpMatch, out: &mut Vec<u16>) {
    let mut index = 0usize;
    while index < template.len() {
        let unit = template[index];
        if unit != u16::from(b'$') || index + 1 == template.len() {
            out.push(unit);
            index += 1;
            continue;
        }
        let next = template[index + 1];
        let mut consumed = 1usize;
        match next {
            0x24 => {
                out.push(0x24);
                consumed = 2;
            }
            0x26 => {
                push_range(out, input, &matched.range);
                consumed = 2;
            }
            0x60 => {
                let prefix = (matched.range.start as usize).min(input.len());
                out.extend_from_slice(&input[..prefix]);
                consumed = 2;
            }
            0x27 => {
                let suffix = (matched.range.end as usize).min(input.len());
                out.extend_from_slice(&input[suffix..]);
                consumed = 2;
            }
            0x3C => {
                if !matched.named_groups.is_empty()
                    && let Some(rel) = template[index + 2..]
                        .iter()
                        .position(|&unit| unit == u16::from(b'>'))
                {
                    let name = String::from_utf16_lossy(&template[index + 2..index + 2 + rel]);
                    if let Some(range) = matched.named_group_range(&name) {
                        push_range(out, input, &range);
                    }
                    consumed = 2 + rel + 1;
                } else {
                    out.push(0x24);
                }
            }
            0x30..=0x39 => {
                let first = usize::from(next - 0x30);
                let two = template
                    .get(index + 2)
                    .filter(|&&s| (0x30..=0x39).contains(&s))
                    .map(|&s| first * 10 + usize::from(s - 0x30));
                let (capture, digits) = match two {
                    Some(v) if v > 0 && v <= matched.captures.len() => (v, 2),
                    _ => (first, 1),
                };
                if capture > 0 && capture <= matched.captures.len() {
                    if let Some(Some(range)) = matched.captures.get(capture - 1) {
                        push_range(out, input, range);
                    }
                    consumed = 1 + digits;
                } else {
                    out.push(0x24);
                }
            }
            _ => out.push(0x24),
        }
        index += consumed;
    }
}

fn call_repl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    replacer: Value,
    input: StringId,
    matched: &RegExpMatch,
) -> R<StringId> {
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        vm.root_temp(replacer);
        let mut args = Vec::with_capacity(matched.captures.len() + 5);
        let whole = slice_range(&mut vm.heap, input, &matched.range);
        vm.root_temp(whole);
        args.push(whole);
        for capture in &matched.captures {
            let value = capture
                .as_ref()
                .map_or(Value::UNDEFINED, |r| slice_range(&mut vm.heap, input, r));
            vm.root_temp(value);
            args.push(value);
        }
        if !matched.named_groups.is_empty() {
            let groups = named_groups_object(vm, &mut *host, input, matched)?;
            vm.root_temp(groups);
            args.push(groups);
        }
        args.push(vnum(matched.range.start));
        let input_value = sv(input);
        vm.root_temp(input_value);
        args.push(input_value);
        let result = vm.call_value(replacer, Value::UNDEFINED, &args, &mut *host)?;
        to_str(vm, result)
    })
}

fn apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    repl: &Replacement,
    input: StringId,
    units: &[u16],
    m: &RegExpMatch,
    out: &mut Vec<u16>,
) -> R<()> {
    match repl {
        Replacement::Function(f) => {
            let id = call_repl(vm, host, *f, input, m)?;
            out.extend_from_slice(&vm.heap.strings.code_units(id));
        }
        Replacement::Template(template) => expand_tmpl(template, units, m, out),
    }
    Ok(())
}

fn intern_units(heap: &mut Heap, units: &[u16]) -> R<StringId> {
    if units.len() > u32::MAX as usize {
        return Err(err(ErrorKind::RangeError, "Invalid string length"));
    }
    Ok(heap.strings.intern_utf16(units))
}

fn replace_re(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    arg: &RegexArg,
    repl: &Replacement,
    global: bool,
) -> R<StringId> {
    let units = vm.heap.strings.code_units(input);
    let mut out = Vec::new();
    if !global {
        let Some(m) = exec_at(vm, arg, input, 0)? else {
            return Ok(input);
        };
        out.extend_from_slice(&units[..m.range.start as usize]);
        apply(vm, host, repl, input, &units, &m, &mut out)?;
        out.extend_from_slice(&units[m.range.end as usize..]);
        return intern_units(&mut vm.heap, &out);
    }
    let len = units.len();
    let mut last_end = 0usize;
    let mut cursor = 0usize;
    while cursor <= len {
        let Some(m) = exec_at(vm, arg, input, cursor as u32)? else {
            break;
        };
        let (start, end) = (m.range.start as usize, m.range.end as usize);
        let written = out.len();
        out.extend_from_slice(&units[last_end..start]);
        apply(vm, host, repl, input, &units, &m, &mut out)?;
        vm.charge_work((out.len() - written + end - start) as u64)?;
        last_end = end;
        cursor = if start == end {
            advance(&units, m.range.end, arg.flags.0 & UNICODE_MASK != 0) as usize
        } else {
            end
        };
    }
    out.extend_from_slice(&units[last_end..]);
    intern_units(&mut vm.heap, &out)
}

fn run_replace_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    search: StringId,
    repl: &Replacement,
    all: bool,
) -> R<StringId> {
    let units = vm.heap.strings.code_units(search);
    let escaped = escape_pat(&units);
    let source = vm.heap.strings.intern_utf16(&escaped);
    replace_re(vm, host, input, &rarg(source, RegExpFlags(0)), repl, all)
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
                let flags_id = to_str(vm, flags)?;
                if !vm
                    .heap
                    .strings
                    .code_units(flags_id)
                    .contains(&u16::from(b'g'))
                {
                    return Err(terr("replaceAll requires a global RegExp"));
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
        let input = to_str(vm, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let search_id = to_str(vm, search)?;
        vm.root_temp(sv(search_id));
        let repl = if is_callable(vm, replace_value) {
            Replacement::Function(replace_value)
        } else {
            let id = to_str(vm, replace_value)?;
            vm.root_temp(sv(id));
            Replacement::Template(vm.heap.strings.code_units(id))
        };
        let result = run_replace_string(vm, &mut *host, input, search_id, &repl, all)?;
        Ok(sv(result))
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

fn s_split(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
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
        let input = to_str_with_host(vm, host, receiver)?;
        let input_value = sv(input);
        vm.root_temp(input_value);
        let lim = if limit.is_undefined() {
            u32::MAX
        } else {
            crate::vm::ops::to_int32_with_host(vm, host, limit)? as u32
        };
        let separator_id = to_str_with_host(vm, host, separator)?;
        if lim == 0 {
            return make_array_owned(vm, Vec::new());
        }
        if separator.is_undefined() {
            return make_array_owned(vm, vec![input_value]);
        }
        vm.charge_work(u64::from(vm.heap.strings.len(input)))?;
        let parts = string_ops::split_str(&mut vm.heap, input, Some(separator_id), lim as usize);
        vm.charge_work(parts.len() as u64)?;
        let values = parts.into_iter().map(sv).collect();
        make_array_owned(vm, values)
    })
}

macro_rules! uri_global {
    ($name:ident, $func:path) => {
        fn $name(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, _t: Value, args: &[Value]) -> R<Value> {
            let id = to_str(vm, arg(args, 0))?;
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
    let prototype_atom = vm.atoms.intern("prototype");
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
        let next_atom = vm.atoms.intern("next");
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
    let slot_atom = vm.atoms.intern("__ks_string_iter_proto");
    vm.declare_global(slot_atom, string_iter_proto_value, true);
    let _ = global_fn(vm, "encodeURI", g_encode_uri);
    let _ = global_fn(vm, "encodeURIComponent", g_encode_comp);
    let _ = global_fn(vm, "decodeURI", g_decode_uri);
    let _ = global_fn(vm, "decodeURIComponent", g_decode_comp);
    collator::install(vm, host, proto);
}

#[cfg(test)]
mod tests {
    use super::super::SYMBOL_ITERATOR;
    use super::super::test_util::{TestEnv, err_kind};
    use crate::atom::Atom;
    use crate::error::ErrorKind;
    use crate::value::Value;

    fn eval(src: &str) -> String {
        crate::eval_fresh(src).unwrap_or_else(|error| panic!("eval failed for {src}: {error}"))
    }

    #[test]
    fn string_iterator_prototype_shape_and_ancestry() {
        let cases: &[(&str, &str)] = &[
            (
                r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());var x=Object.getOwnPropertyDescriptor(p,Symbol.toStringTag);return [x.value,x.writable,x.enumerable,x.configurable].join('|')})()"#,
                "String Iterator|false|false|true",
            ),
            (
                r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());return [p[Symbol.toStringTag],Object.prototype.toString.call('ab'[Symbol.iterator]())].join('|')})()"#,
                "String Iterator|[object String Iterator]",
            ),
            (
                r#"[Object.getPrototypeOf(Object.getPrototypeOf(''[Symbol.iterator]()))===Iterator.prototype, Object.getPrototypeOf(''[Symbol.iterator]())===Object.prototype].join('|')"#,
                "true|false",
            ),
            (
                r#"(function(){var n=Object.getPrototypeOf(new String()[Symbol.iterator]()).next;var d=Object.getOwnPropertyDescriptor(n,'length'),m=Object.getOwnPropertyDescriptor(n,'name');return [typeof n,m.value,d.value,d.writable,d.enumerable,d.configurable].join('|')})()"#,
                "function|next|0|false|false|true",
            ),
            (
                r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());return [Reflect.ownKeys(p).map(String).join(','),p[Symbol.iterator]()===p,Object.getPrototypeOf(p)===Iterator.prototype].join('|')})()"#,
                "next,Symbol(Symbol.toStringTag)|true|true",
            ),
            (
                r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());var t1=false,t2=false;try{p.next.call({})}catch(e){t1=e instanceof TypeError}var it='x'[Symbol.iterator]();try{p.next.call(Object.create(it))}catch(e){t2=e instanceof TypeError}return [t1,t2].join('|')})()"#,
                "true|true",
            ),
            (
                r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());var orig=p.next;p.next=function(){var r=orig.call(this);if(!r.done)r.value=r.value.toUpperCase();return r};try{var it='ab'[Symbol.iterator]();var out=[],st,it2='ab'[Symbol.iterator]();while(!(st=it2.next()).done)out.push(st.value);return [it.next().value,out.join(''),Object.getPrototypeOf('ab'[Symbol.iterator]())===p].join('|')}finally{p.next=orig}})()"#,
                "A|AB|true",
            ),
            (
                r#"(function(){var it='a\ud83d\ude00b'[Symbol.iterator](),out=[],s;while(!(s=it.next()).done)out.push(s.value);return out.join('|')+'|'+it.next().done+'|'+Object.keys(it).length})()"#,
                "a|😀|b|true|0",
            ),
            (
                r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());Object.defineProperty(p,Symbol.toStringTag,{configurable:true,get:function(){return new String('x')}});var r=Object.prototype.toString.call('a'[Symbol.iterator]());delete p[Symbol.toStringTag];return r+'|'+Object.prototype.toString.call('a'[Symbol.iterator]())})()"#,
                "[object Object]|[object Iterator]",
            ),
        ];
        for (script, expected) in cases {
            assert_eq!(&eval(script), expected, "{script}");
        }
    }

    #[test]
    fn string_iterator_preserves_unpaired_units_and_cross_rope_pairs() {
        let src = r#"
            var a = String.fromCharCode(120, 55296, 55296);
            var b = String.fromCharCode(56320, 56320, 55296);
            var it = (a + b)[Symbol.iterator](), result = [], step;
            while (!(step = it.next()).done) {
                result.push(step.value.codePointAt(0));
            }
            var items = [...(a + b)];
            result.push(it.next().done, items.length, items[2].codePointAt(0));
            result.join()
        "#;
        assert_eq!(
            crate::eval_fresh(src).unwrap(),
            "120,55296,65536,56320,55296,true,5,65536"
        );
    }

    #[test]
    fn regexp_replace_split_match_and_iterators() {
        let mut env = TestEnv::new();
        env.cases(&[
            ("'aa'.match(/a/g)[0] + 'ab'.match(/a(b)/)[1]", "ab"),
            ("'2026-12'.replace(/(\\d{4})-(\\d{2})/, '$2/$1')", "12/2026"),
        ]);
        assert_eq!(err_kind("'aaa'.replaceAll(/a/, 'b')"), ErrorKind::TypeError);
        assert_eq!(err_kind("'a1'.matchAll(/(\\d)/)"), ErrorKind::TypeError);
        let atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let text = Value::from_string(env.vm.heap.strings.intern_str("a😀"));
        let method = crate::vm::get_property(&mut env.vm, &mut env.host, text, atom).unwrap();
        let iter = env.vm.call_value(method, text, &[], &mut env.host).unwrap();
        let next_atom = env.vm.atoms.intern("next");
        let next = crate::vm::get_property(&mut env.vm, &mut env.host, iter, next_atom).unwrap();
        let result = env.vm.call_value(next, iter, &[], &mut env.host).unwrap();
        let value_atom = env.vm.atoms.intern("value");
        let value =
            crate::vm::get_property(&mut env.vm, &mut env.host, result, value_atom).unwrap();
        let id = value.as_string().expect("string");
        assert_eq!(env.vm.heap.strings.to_rust_string_lossy(id), "a");
    }

    #[test]
    fn annex_b_html_and_uri_edge_cases() {
        let mut env = TestEnv::new();
        env.cases(&[
            ("'x'.bold()", "<b>x</b>"),
            ("'x'.anchor('a\"b&c')", "<a name=\"a&quot;b&c\">x</a>"),
            ("encodeURIComponent('é') + unescape('%u0041')", "%C3%A9A"),
            ("escape('😀')", "%uD83D%uDE00"),
            ("decodeURIComponent('%E2%82%AC')", "€"),
        ]);
        for source in [
            "encodeURI(String.fromCharCode(0xD800))",
            "decodeURIComponent('%C0%AF')",
        ] {
            assert_eq!(err_kind(source), ErrorKind::UriError, "{source}");
        }
    }
}
