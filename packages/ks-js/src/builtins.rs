// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builtin registration hub, shared native helpers, and core Wave-1 globals.

pub mod annex_b_string;
pub mod array_ops;
pub mod bigint_ops;
pub mod bootstrap;
pub mod collections_ops;
pub mod date_math;
pub mod json_codec;
pub mod math_ops;
pub mod number_ops;
pub mod regexp_cache;
pub mod string_ops;
pub mod typed_array_ops;
pub mod uri;

use num_bigint::BigInt;

use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_IS_PROTO, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::value::{ElementsId, ObjectId, ShapeId, StringId, Value};
use crate::vm::{NativeFnPtr, Vm, ops, set_property};

pub(crate) type R<T> = Result<T, JsError>;
pub(crate) const TRUE: Value = Value::TRUE;
pub(crate) const FALSE: Value = Value::FALSE;

pub(crate) fn err(kind: ErrorKind, message: &str) -> JsError {
    JsError::new(kind, message)
}

pub(crate) fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

pub(crate) fn to_bool(vm: &Vm, value: Value) -> bool {
    ops::to_boolean(vm, value)
}

pub(crate) fn to_num(vm: &Vm, value: Value) -> R<f64> {
    ops::to_number(vm, value)
}

pub(crate) fn to_i32(vm: &Vm, value: Value) -> R<i32> {
    ops::to_int32(vm, value)
}

pub(crate) fn to_str(vm: &mut Vm, value: Value) -> R<StringId> {
    let text = ops::to_string_value(vm, value)?;
    text.as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "string conversion failed"))
}

pub(crate) fn to_text(vm: &mut Vm, value: Value) -> R<String> {
    let id = to_str(vm, value)?;
    Ok(vm.heap.strings.to_rust_string_lossy(id))
}

pub(crate) fn sval(vm: &mut Vm, text: &str) -> Value {
    Value::from_string(vm.heap.strings.intern_str(text))
}

pub(crate) fn with_roots<T, F: FnOnce(&mut Vm) -> R<T>>(vm: &mut Vm, f: F) -> R<T> {
    let base = vm.enter_roots();
    let result = f(vm);
    vm.exit_roots(base);
    result
}

pub(crate) fn alloc_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto;
    header.flags |= FLAG_IS_PROTO;
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    vm.root_temp(Value::from_object(id));
    id
}

pub(crate) fn fresh_object(
    vm: &mut Vm,
    kind: ObjectKind,
    class: SlabClass,
    shape: ShapeId,
    proto: Option<ObjectId>,
) -> ObjectId {
    let mut header = ObjHeader::new(kind);
    header.shape = shape;
    header.proto = proto;
    vm.rooted_alloc_object(class, header)
}

pub(crate) fn set_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    value: Value,
) {
    let atom = vm.atoms.intern(name);
    let _ = set_property(vm, host, target, atom, value, false);
}

pub(crate) fn method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    func: NativeFnPtr,
) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    let _ = set_property(vm, host, target, atom, native, false);
}

pub(crate) fn ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    func: NativeFnPtr,
    proto: Option<ObjectId>,
) -> Value {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    if let Some(proto) = proto {
        set_prop(vm, host, native, "prototype", Value::from_object(proto));
    }
    vm.declare_global(atom, native, true);
    native
}

pub(crate) fn global_fn(vm: &mut Vm, name: &str, func: NativeFnPtr) -> Value {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    vm.declare_global(atom, native, true);
    native
}

pub(crate) fn array_id(vm: &Vm, value: Value) -> R<ObjectId> {
    let id = value
        .as_object()
        .ok_or_else(|| err(ErrorKind::TypeError, "array method called on non-object"))?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array {
        return Err(err(
            ErrorKind::TypeError,
            "array method called on non-array",
        ));
    }
    Ok(id)
}

pub(crate) fn array_len(vm: &Vm, id: ObjectId) -> u32 {
    vm.heap
        .header(id)
        .elements
        .map_or(0, |elements| vm.heap.elements.len(elements))
}

pub(crate) fn array_get(vm: &Vm, id: ObjectId, index: u32) -> Value {
    let Some(elements) = vm.heap.header(id).elements else {
        return Value::UNDEFINED;
    };
    match vm.heap.elements.get_elem(elements, index) {
        Some(Value::EMPTY) | None => Value::UNDEFINED,
        Some(value) => value,
    }
}

pub(crate) fn ensure_elements(vm: &mut Vm, id: ObjectId) -> Option<ElementsId> {
    let header = vm.heap.header(id);
    if let Some(elements) = header.elements {
        return Some(elements);
    }
    let elements = vm.heap.alloc_elements(ElementsKind::Empty);
    let mut next = header;
    next.elements = Some(elements);
    vm.heap.set_header(id, &next);
    Some(elements)
}

pub(crate) fn set_array_values(vm: &mut Vm, id: ObjectId, values: &[Value]) {
    let mut kind = ElementsKind::Empty;
    for (index, &value) in values.iter().enumerate() {
        kind.set(index as u32, value);
    }
    let new_id = vm.heap.alloc_elements(kind);
    let header = vm.heap.header(id);
    if let Some(old) = header.elements {
        vm.heap.elements.free(old);
    }
    let mut next = header;
    next.elements = Some(new_id);
    vm.heap.set_header(id, &next);
}

pub(crate) fn make_array(vm: &mut Vm, values: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        for &value in values {
            vm.root_temp(value);
        }
        let id = fresh_object(
            vm,
            ObjectKind::Array,
            SlabClass::Class0,
            ShapeId::DENSE_ARRAY,
            vm.intrinsics.array_proto,
        );
        let value = Value::from_object(id);
        vm.root_temp(value);
        set_array_values(vm, id, values);
        Ok(value)
    })
}

pub(crate) fn array_with_len(vm: &mut Vm, len: u32) -> R<Value> {
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Array,
            SlabClass::Class0,
            ShapeId::DENSE_ARRAY,
            vm.intrinsics.array_proto,
        );
        let value = Value::from_object(id);
        vm.root_temp(value);
        let kind = if len == 0 {
            ElementsKind::Empty
        } else {
            ElementsKind::PackedValues(vec![Value::EMPTY; len as usize])
        };
        let elements = vm.heap.alloc_elements(kind);
        let mut header = vm.heap.header(id);
        header.elements = Some(elements);
        vm.heap.set_header(id, &header);
        Ok(value)
    })
}

pub(crate) fn normalize_index(vm: &mut Vm, value: Value, len: u32, default: u32) -> R<u32> {
    if value.is_undefined() {
        return Ok(default);
    }
    let number = to_num(vm, value)?;
    if number.is_nan() {
        return Ok(0);
    }
    let mut index = number.trunc() as i64;
    if index < 0 {
        index += i64::from(len);
    }
    Ok(index.clamp(0, i64::from(len)) as u32)
}

fn bigint_to_f64(vm: &Vm, value: Value) -> Option<f64> {
    value
        .as_bigint()
        .and_then(|id| vm.heap.bigint(id))
        .map(|big| big.to_string().parse::<f64>().unwrap_or(f64::NAN))
}

fn object_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    if source.is_object() {
        return Ok(source);
    }
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        Ok(Value::from_object(id))
    })
}

fn object_create(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let proto_value = arg(args, 0);
    let proto = if proto_value.is_null() {
        None
    } else {
        Some(
            proto_value
                .as_object()
                .ok_or_else(|| err(ErrorKind::TypeError, "prototype must be an object or null"))?,
        )
    };
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            proto,
        );
        Ok(Value::from_object(id))
    })
}

fn object_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let keys = crate::vm::own_enumerable_keys(vm, host, arg(args, 0))?;
    make_array(vm, &keys)
}

fn object_assign(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = arg(args, 0);
    if !target.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "Object.assign target must be an object",
        ));
    }
    with_roots(vm, |vm| {
        for &source in args.iter().skip(1) {
            if source.is_nullish() {
                continue;
            }
            let keys = crate::vm::own_enumerable_keys(vm, host, source)?;
            for key in keys {
                vm.root_temp(key);
                let value = crate::vm::get_element(vm, host, source, key)?;
                vm.root_temp(value);
                let atom = ops::value_to_atom(vm, key)?;
                set_property(vm, host, target, atom, value, false)?;
            }
        }
        Ok(target)
    })
}

fn has_own_property(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let key = arg(args, 0);
    let atom = ops::value_to_atom(vm, key)?;
    let Some(id) = this.as_object() else {
        return Ok(FALSE);
    };
    let header = vm.heap.header(id);
    if let Some(index) = key.as_i32()
        && header.kind != ObjectKind::TypedArray
        && let Ok(index) = u32::try_from(index)
        && let Some(elements) = header.elements
        && let Some(value) = vm.heap.elements.get_elem(elements, index)
    {
        return Ok(if value.is_empty() { FALSE } else { TRUE });
    }
    let own = if header.shape == ShapeId::DICT {
        vm.heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|dict| dict.contains_key(atom))
    } else {
        vm.heap.shapes.lookup(header.shape, atom).is_some()
    };
    Ok(if own { TRUE } else { FALSE })
}

fn object_to_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let text = if let Some(id) = this.as_object() {
        match vm.heap.header(id).kind {
            ObjectKind::Array => "[object Array]",
            ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => "[object Function]",
            _ => "[object Object]",
        }
    } else if this.is_string() {
        "[object String]"
    } else if this.is_number() {
        "[object Number]"
    } else if this.is_bool() {
        "[object Boolean]"
    } else {
        "[object Object]"
    };
    Ok(sval(vm, text))
}

fn function_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Err(err(
        ErrorKind::TypeError,
        "Function constructor is not supported",
    ))
}

fn function_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this_arg = arg(args, 0);
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    vm.call_value(this, this_arg, rest, host)
}

fn function_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this_arg = arg(args, 0);
    let array = arg(args, 1);
    let mut collected = Vec::new();
    if let Some(id) = array.as_object() {
        let length = array_len(vm, id);
        for index in 0..length {
            collected.push(array_get(vm, id, index));
        }
    }
    vm.call_value(this, this_arg, &collected, host)
}

fn boolean_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    Ok(if to_bool(vm, arg(args, 0)) {
        TRUE
    } else {
        FALSE
    })
}

fn number_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if args.is_empty() {
        return Ok(Value::from_i32(0));
    }
    let source = args[0];
    if source.is_bigint() {
        let number = bigint_to_f64(vm, source).unwrap_or(f64::NAN);
        return Ok(Value::from_number(number));
    }
    Ok(Value::from_number(to_num(vm, source)?))
}

fn is_nan(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    Ok(if to_num(vm, arg(args, 0))?.is_nan() {
        TRUE
    } else {
        FALSE
    })
}

fn is_finite(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    Ok(if to_num(vm, arg(args, 0))?.is_finite() {
        TRUE
    } else {
        FALSE
    })
}

fn parse_int_impl(text: &str, radix: i32) -> f64 {
    let trimmed = text.trim_start();
    let (negative, rest) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let mut base = radix;
    let mut digits = rest;
    if base == 0 {
        if let Some(stripped) = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
        {
            base = 16;
            digits = stripped;
        } else {
            base = 10;
        }
    } else if base == 16
        && let Some(stripped) = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
    {
        digits = stripped;
    }
    if !(2..=36).contains(&base) {
        return f64::NAN;
    }
    let mut value = 0.0f64;
    let mut count = 0usize;
    for ch in digits.chars() {
        let Some(digit) = ch.to_digit(base as u32) else {
            break;
        };
        value = value * f64::from(base) + f64::from(digit);
        count += 1;
    }
    if count == 0 {
        return f64::NAN;
    }
    if negative { -value } else { value }
}

fn parse_int(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let text = to_text(vm, arg(args, 0))?;
    let radix = if args.len() > 1 {
        let n = to_num(vm, args[1])?;
        if n.is_nan() { 0 } else { n.trunc() as i32 }
    } else {
        0
    };
    Ok(Value::from_number(parse_int_impl(&text, radix)))
}

fn parse_float(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text = to_text(vm, arg(args, 0))?;
    let trimmed = text.trim_start();
    let bytes = trimmed.as_bytes();
    let mut end = 0usize;
    if matches!(bytes.first(), Some(b'+') | Some(b'-')) {
        end = 1;
    }
    let mut seen_digit = false;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
        seen_digit = true;
    }
    if end < bytes.len() && bytes[end] == b'.' {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
            seen_digit = true;
        }
    }
    if seen_digit && end < bytes.len() && matches!(bytes[end], b'e' | b'E') {
        let mut exp = end + 1;
        if exp < bytes.len() && matches!(bytes[exp], b'+' | b'-') {
            exp += 1;
        }
        let digits_start = exp;
        while exp < bytes.len() && bytes[exp].is_ascii_digit() {
            exp += 1;
        }
        if exp > digits_start {
            end = exp;
        }
    }
    if !seen_digit {
        return Ok(Value::from_f64(f64::NAN));
    }
    let value = trimmed[..end].parse::<f64>().unwrap_or(f64::NAN);
    Ok(Value::from_number(value))
}

fn bigint_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    if source.is_bigint() {
        return Ok(source);
    }
    let big = if source.is_number() {
        let number = to_num(vm, source)?;
        if !number.is_finite() || number.fract() != 0.0 {
            return Err(err(
                ErrorKind::RangeError,
                "cannot convert a non-integer to BigInt",
            ));
        }
        BigInt::parse_bytes(format!("{:.0}", number).as_bytes(), 10).unwrap_or_default()
    } else if source.is_string() {
        let text = to_text(vm, source)?;
        parse_bigint_text(text.trim())?
    } else if source.is_bool() {
        BigInt::from(if to_bool(vm, source) { 1 } else { 0 })
    } else {
        return Err(err(ErrorKind::TypeError, "cannot convert value to BigInt"));
    };
    let id = vm.heap.alloc_bigint(big);
    Ok(Value::from_bigint(id))
}

fn parse_bigint_text(text: &str) -> R<BigInt> {
    if text.is_empty() {
        return Ok(BigInt::from(0));
    }
    let (negative, body) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = text.strip_prefix('+') {
        (false, rest)
    } else {
        (false, text)
    };
    let (radix, digits) =
        if let Some(rest) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
            (16, rest)
        } else if let Some(rest) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
            (8, rest)
        } else if let Some(rest) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
            (2, rest)
        } else {
            (10, body)
        };
    let Some(mut value) = BigInt::parse_bytes(digits.as_bytes(), radix) else {
        return Err(err(ErrorKind::SyntaxError, "invalid BigInt string"));
    };
    if negative {
        value = -value;
    }
    Ok(value)
}

fn string_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if args.is_empty() {
        return Ok(Value::from_string(StringId::EMPTY));
    }
    Ok(Value::from_string(to_str(vm, args[0])?))
}

fn string_from_char_code(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let mut units = Vec::with_capacity(args.len());
    for &value in args {
        let number = to_num(vm, value)?;
        let unit = if number.is_finite() {
            let trunc = number.trunc() as i64;
            trunc.rem_euclid(65_536) as u16
        } else {
            0
        };
        units.push(unit);
    }
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
}

fn string_char_code_at(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_string() else {
        return Ok(Value::from_f64(f64::NAN));
    };
    let index = to_num(vm, arg(args, 0))?;
    if !index.is_finite() || index < 0.0 {
        return Ok(Value::from_f64(f64::NAN));
    }
    let index = index.trunc() as usize;
    let units = vm.heap.strings.code_units(id);
    match units.get(index) {
        Some(&unit) => Ok(Value::from_i32(i32::from(unit))),
        None => Ok(Value::from_f64(f64::NAN)),
    }
}

fn string_slice(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_string() else {
        return Ok(Value::from_string(StringId::EMPTY));
    };
    let length = vm.heap.strings.len(id);
    let start = normalize_index(vm, arg(args, 0), length, 0)?;
    let end = normalize_index(vm, arg(args, 1), length, length)?;
    if start >= end {
        return Ok(Value::from_string(StringId::EMPTY));
    }
    let units = vm.heap.strings.code_units(id);
    let slice = &units[start as usize..end as usize];
    Ok(Value::from_string(vm.heap.strings.intern_utf16(slice)))
}

fn string_index_of(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_string() else {
        return Ok(Value::from_i32(-1));
    };
    let search = to_str(vm, arg(args, 0))?;
    let haystack = vm.heap.strings.code_units(id);
    let needle = vm.heap.strings.code_units(search);
    let from = if args.len() > 1 {
        let n = to_num(vm, args[1])?;
        if n.is_nan() {
            0
        } else {
            (n.trunc() as i64).clamp(0, haystack.len() as i64) as usize
        }
    } else {
        0
    };
    if needle.is_empty() {
        return Ok(Value::from_i32(from as i32));
    }
    for start in from..haystack.len() {
        if haystack.len() - start < needle.len() {
            break;
        }
        if haystack[start..start + needle.len()] == needle[..] {
            return Ok(Value::from_i32(start as i32));
        }
    }
    Ok(Value::from_i32(-1))
}

fn string_split(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_string() else {
        return Err(err(
            ErrorKind::TypeError,
            "String.prototype.split called on non-string",
        ));
    };
    let separator = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(separator);
        if separator.is_undefined() {
            return make_array(vm, &[this]);
        }
        let separator_id = to_str(vm, separator)?;
        let units = vm.heap.strings.code_units(id);
        let sep = vm.heap.strings.code_units(separator_id);
        let mut parts: Vec<Value> = Vec::new();
        if sep.is_empty() {
            for &unit in &units {
                let piece = vm.heap.strings.intern_utf16(&[unit]);
                let value = Value::from_string(piece);
                vm.root_temp(value);
                parts.push(value);
            }
            return make_array(vm, &parts);
        }
        let mut start = 0usize;
        let mut index = 0usize;
        while index + sep.len() <= units.len() {
            if units[index..index + sep.len()] == sep[..] {
                let piece = vm.heap.strings.intern_utf16(&units[start..index]);
                let value = Value::from_string(piece);
                vm.root_temp(value);
                parts.push(value);
                index += sep.len();
                start = index;
            } else {
                index += 1;
            }
        }
        let piece = vm.heap.strings.intern_utf16(&units[start..]);
        let value = Value::from_string(piece);
        vm.root_temp(value);
        parts.push(value);
        make_array(vm, &parts)
    })
}

fn math_unary(vm: &mut Vm, args: &[Value], op: fn(f64) -> f64) -> R<Value> {
    let value = to_num(vm, arg(args, 0))?;
    Ok(Value::from_number(op(value)))
}

macro_rules! math_unary_fn {
    ($name:ident, $method:ident) => {
        fn $name(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> R<Value> {
            math_unary(vm, args, f64::$method)
        }
    };
}

math_unary_fn!(math_floor, floor);
math_unary_fn!(math_ceil, ceil);
math_unary_fn!(math_abs, abs);
math_unary_fn!(math_sqrt, sqrt);
math_unary_fn!(math_sin, sin);
math_unary_fn!(math_cos, cos);
math_unary_fn!(math_round, round);

fn math_pow(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let base = to_num(vm, arg(args, 0))?;
    let exponent = to_num(vm, arg(args, 1))?;
    Ok(Value::from_number(base.powf(exponent)))
}

fn math_minmax(vm: &mut Vm, args: &[Value], min: bool) -> R<Value> {
    let mut result = if min {
        f64::INFINITY
    } else {
        f64::NEG_INFINITY
    };
    for &value in args {
        let number = to_num(vm, value)?;
        if number.is_nan() {
            return Ok(Value::from_f64(f64::NAN));
        }
        result = if min {
            result.min(number)
        } else {
            result.max(number)
        };
    }
    Ok(Value::from_number(result))
}

fn math_min(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    math_minmax(vm, args, true)
}

fn math_max(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    math_minmax(vm, args, false)
}

fn math_imul(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let a = to_i32(vm, arg(args, 0))?;
    let b = to_i32(vm, arg(args, 1))?;
    Ok(Value::from_i32(a.wrapping_mul(b)))
}

fn math_clz32(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = to_i32(vm, arg(args, 0))? as u32;
    Ok(Value::from_i32(value.leading_zeros() as i32))
}

fn make_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Option<ObjectId>,
    name: &str,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class2,
            ShapeId::EMPTY,
            proto,
        );
        let value = Value::from_object(id);
        vm.root_temp(value);
        if !arg(args, 0).is_undefined() {
            let message = Value::from_string(to_str(vm, arg(args, 0))?);
            vm.root_temp(message);
            set_prop(vm, host, value, "message", message);
        }
        let name_value = sval(vm, name);
        vm.root_temp(name_value);
        set_prop(vm, host, value, "name", name_value);
        Ok(value)
    })
}

macro_rules! error_ctor_fn {
    ($name:ident, $proto:ident, $label:literal) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> R<Value> {
            let proto = vm.intrinsics.$proto;
            make_error(vm, host, proto, $label, args)
        }
    };
}

error_ctor_fn!(error_ctor, error_proto, "Error");
error_ctor_fn!(type_error_ctor, type_error_proto, "TypeError");
error_ctor_fn!(range_error_ctor, range_error_proto, "RangeError");
error_ctor_fn!(
    reference_error_ctor,
    reference_error_proto,
    "ReferenceError"
);
error_ctor_fn!(syntax_error_ctor, syntax_error_proto, "SyntaxError");
error_ctor_fn!(eval_error_ctor, eval_error_proto, "EvalError");
error_ctor_fn!(uri_error_ctor, uri_error_proto, "URIError");

/// Installs the core Wave-1 builtins and returns the realm intrinsic table.
pub fn install_bootstrap_realm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Intrinsics, JsError> {
    bootstrap::install(vm, host)
}
