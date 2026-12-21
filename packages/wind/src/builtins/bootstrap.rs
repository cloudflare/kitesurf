// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal Wave-1 realm bootstrap: arrays, regex, typed arrays, DataView, and install.

use std::cell::RefCell;

use super::array_ops::{self, IndexEqMode};
use super::{
    FALSE, R, TRUE, alloc_proto, append_string_utf8, arg, array_get, array_id, array_len,
    array_with_len, ctor, dataview_buffer, dataview_offset, err, ensure_elements, fresh_object,
    global_fn, make_array, make_array_owned, method, normalize_index, set_array_values, set_prop,
    to_bool, to_i32, to_num, to_str, to_text, with_roots,
};
use crate::error::ErrorKind;
use crate::heap::{ArrayBufferData, ElementsKind, ObjHeader, ObjectKind, SlabClass, TypedArrayData};
use crate::host::HostHooks;
use crate::realm::{
    Intrinsics, TYPED_DATA_VIEW, TYPED_FLOAT64, TYPED_INT32, TYPED_UINT32, TYPED_UINT8,
    typed_elem_size,
};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{Vm, ops, set_element};

const NON_REGEXP_ERROR: &str = "RegExp.prototype.test called on non-RegExp";

fn array_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if args.len() == 1
        && let Some(number) = args[0].as_f64()
    {
        if !number.is_finite()
            || number < 0.0
            || number.fract() != 0.0
            || number > f64::from(u32::MAX)
        {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        return array_with_len(vm, number as u32);
    }
    make_array(vm, args)
}

fn array_is_array(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let is_array = arg(args, 0)
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Array);
    Ok(if is_array { TRUE } else { FALSE })
}

fn array_push(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = array_id(vm, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &value in args {
            vm.root_temp(value);
        }
        let Some(elements) = ensure_elements(vm, id) else {
            return Ok(Value::from_i32(0));
        };
        let mut len = array_len(vm, id);
        for &value in args {
            vm.heap.elements.set_elem(elements, len, value);
            len += 1;
        }
        Ok(Value::from_number(f64::from(len)))
    })
}

fn array_pop(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    let id = array_id(vm, this)?;
    let Some(elements) = vm.heap.elements_of(id) else {
        return Ok(Value::UNDEFINED);
    };
    let len = vm.heap.elements.len(elements);
    if len == 0 {
        return Ok(Value::UNDEFINED);
    }
    let Some(kind) = vm.heap.elements.get_mut(elements) else {
        return Ok(Value::UNDEFINED);
    };
    if let ElementsKind::Sparse(map) = kind {
        let removed = map.remove(&(len - 1)).filter(|value| !value.is_empty());
        return Ok(removed.unwrap_or(Value::UNDEFINED));
    }
    Ok(array_ops::pop_dense(kind).unwrap_or(Value::UNDEFINED))
}

fn array_slice(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = array_id(vm, this)?;
    let len = array_len(vm, id);
    let start = normalize_index(vm, arg(args, 0), len, 0)?;
    let end = normalize_index(vm, arg(args, 1), len, len)?;
    if let Some(kind) = vm
        .heap
        .elements_of(id)
        .and_then(|elements| vm.heap.elements.get(elements))
        .and_then(|kind| array_ops::slice_dense(kind, start, end))
    {
        return with_roots(vm, |vm| {
            vm.root_temp(this);
            let id = fresh_object(
                vm,
                ObjectKind::Array,
                SlabClass::Class0,
                ShapeId::DENSE_ARRAY,
                vm.intrinsics.array_proto,
            );
            let value = Value::from_object(id);
            vm.root_temp(value);
            let elements = vm.heap.alloc_elements(kind);
            let mut header = vm.heap.header(id);
            header.elements = Some(elements);
            vm.heap.set_header(id, &header);
            Ok(value)
        });
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut values = Vec::with_capacity((end - start) as usize);
        for index in start..end {
            let value = array_get(vm, id, index);
            vm.root_temp(value);
            values.push(value);
        }
        make_array_owned(vm, values)
    })
}

fn array_join(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = array_id(vm, this)?;
    let separator = arg(args, 0);
    let separator_id = if separator.is_undefined() {
        None
    } else {
        Some(to_str(vm, separator)?)
    };
    let Some(elements) = vm.heap.elements_of(id) else {
        return Ok(super::sval(vm, ""));
    };
    let len = vm.heap.elements.len(elements);
    let mut out = String::with_capacity((len as usize).min(64) * 8);
    for index in 0..len {
        if index > 0 {
            if let Some(seed) = separator_id {
                append_string_utf8(&vm.heap.strings, seed, &mut out);
            } else {
                out.push(',');
            }
        }
        let value = match vm.heap.elements.get_elem(elements, index) {
            Some(value) if !value.is_empty() => value,
            _ => Value::UNDEFINED,
        };
        if value.is_nullish() {
            continue;
        }
        let text = if let Some(id) = value.as_string() {
            id
        } else {
            to_str(vm, value)?
        };
        append_string_utf8(&vm.heap.strings, text, &mut out);
    }
    Ok(super::sval(vm, &out))
}

fn array_map(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = array_id(vm, this)?;
    let callback = arg(args, 0);
    let len = array_len(vm, id);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        let mut results = Vec::with_capacity(len as usize);
        for index in 0..len {
            let value = array_get(vm, id, index);
            vm.root_temp(value);
            let mapped = vm.call_value(
                callback,
                Value::UNDEFINED,
                &[value, Value::from_i32(index as i32), this],
                host,
            )?;
            vm.root_temp(mapped);
            results.push(mapped);
        }
        make_array_owned(vm, results)
    })
}

fn array_reduce(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = array_id(vm, this)?;
    let callback = arg(args, 0);
    let len = array_len(vm, id);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        let (mut acc, start) = if args.len() > 1 {
            (args[1], 0)
        } else if len > 0 {
            (array_get(vm, id, 0), 1)
        } else {
            return Err(err(
                ErrorKind::TypeError,
                "Reduce of empty array with no initial value",
            ));
        };
        vm.root_temp(acc);
        for index in start..len {
            let value = array_get(vm, id, index);
            vm.root_temp(value);
            acc = vm.call_value(
                callback,
                Value::UNDEFINED,
                &[acc, value, Value::from_i32(index as i32), this],
                host,
            )?;
            vm.root_temp(acc);
        }
        Ok(acc)
    })
}

fn array_index_of(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = array_id(vm, this)?;
    let search = arg(args, 0);
    let len = array_len(vm, id);
    let from = if args.len() > 1 {
        let n = to_num(vm, args[1])?;
        if n.is_nan() {
            0
        } else {
            (n.trunc() as i64).clamp(0, i64::from(len)) as u32
        }
    } else {
        0
    };
    let Some(elements) = vm.heap.elements_of(id) else {
        return Ok(Value::from_i32(-1));
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return Ok(Value::from_i32(-1));
    };
    match kind {
        ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_) => {
            if let Some(index) =
                array_ops::index_of_dense(kind, search, from, IndexEqMode::StrictEq)
            {
                return Ok(Value::from_i32(index as i32));
            }
        }
        ElementsKind::PackedValues(data) => {
            for (index, &value) in data.iter().enumerate().skip(from as usize) {
                if !value.is_empty() && ops::strict_eq_value(vm, value, search) {
                    return Ok(Value::from_i32(index as i32));
                }
            }
        }
        ElementsKind::Sparse(_) => {
            for index in from..len {
                let value = array_get(vm, id, index);
                if ops::strict_eq_value(vm, value, search) {
                    return Ok(Value::from_i32(index as i32));
                }
            }
        }
        ElementsKind::Empty => {}
    }
    Ok(Value::from_i32(-1))
}

fn array_splice(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = array_id(vm, this)?;
    let len = array_len(vm, id);
    let start = normalize_index(vm, arg(args, 0), len, 0)?;
    let delete_count = if args.len() < 2 || arg(args, 1).is_undefined() {
        len - start
    } else {
        let n = to_num(vm, arg(args, 1))?;
        if n.is_nan() || n < 0.0 {
            0
        } else {
            (n.trunc() as u32).min(len - start)
        }
    };
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &item in args.iter().skip(2) {
            vm.root_temp(item);
        }
        let items = if args.len() > 2 { &args[2..] } else { &[] };
        let mut current = Vec::with_capacity(len as usize);
        for index in 0..len {
            let value = array_get(vm, id, index);
            vm.root_temp(value);
            current.push(value);
        }
        let removed: Vec<Value> = current[start as usize..(start + delete_count) as usize].to_vec();
        let mut next = Vec::with_capacity(current.len() - removed.len() + items.len());
        next.extend_from_slice(&current[..start as usize]);
        next.extend_from_slice(items);
        next.extend_from_slice(&current[(start + delete_count) as usize..]);
        set_array_values(vm, id, &next);
        make_array_owned(vm, removed)
    })
}

fn sort_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    comparator: Value,
    left: Value,
    right: Value,
) -> R<f64> {
    if comparator.is_undefined() || comparator.is_null() {
        let a = to_text(vm, left)?;
        let b = to_text(vm, right)?;
        return Ok(match a.cmp(&b) {
            core::cmp::Ordering::Less => -1.0,
            core::cmp::Ordering::Equal => 0.0,
            core::cmp::Ordering::Greater => 1.0,
        });
    }
    let result = vm.call_value(comparator, Value::UNDEFINED, &[left, right], host)?;
    let number = to_num(vm, result)?;
    Ok(if number.is_nan() { 0.0 } else { number })
}

fn array_sort(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = array_id(vm, this)?;
    let comparator = arg(args, 0);
    let len = array_len(vm, id);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let mut values = Vec::with_capacity(len as usize);
        for index in 0..len {
            let value = array_get(vm, id, index);
            vm.root_temp(value);
            values.push(value);
        }
        let mut i = 1usize;
        while i < values.len() {
            let item = values[i];
            let mut j = i;
            while j > 0 {
                let order = sort_compare(vm, host, comparator, values[j - 1], item)?;
                if order <= 0.0 {
                    break;
                }
                values[j] = values[j - 1];
                j -= 1;
            }
            values[j] = item;
            i += 1;
        }
        set_array_values(vm, id, &values);
        Ok(this)
    })
}

type CachedRegex = (String, String, regress::Regex);

thread_local! {
    static REGEXP_CACHE: RefCell<Vec<CachedRegex>> = const { RefCell::new(Vec::new()) };
}

#[inline(never)]
fn cached_regexp_find(
    cache: &mut Vec<CachedRegex>,
    pattern: String,
    flags: String,
    text: &str,
) -> R<bool> {
    if let Some(entry) = cache.iter().find(|e| e.0 == pattern && e.1 == flags) {
        return Ok(entry.2.find(text).is_some());
    }
    let regex = regress::Regex::with_flags(&pattern, flags.as_str())
        .map_err(|_| err(ErrorKind::SyntaxError, "invalid regular expression"))?;
    let matched = regex.find(text).is_some();
    if cache.len() >= 8 {
        cache.remove(0);
    }
    cache.push((pattern, flags, regex));
    Ok(matched)
}

fn regexp_test(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let non_regexp = || err(ErrorKind::TypeError, NON_REGEXP_ERROR);
    let id = this
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::RegExp)
        .ok_or_else(non_regexp)?;
    let header = vm.heap.header(id);
    let Some(data) = vm.heap.regexps.get_raw(header.payload as u32).copied() else {
        return Err(err(ErrorKind::TypeError, "invalid RegExp object"));
    };
    let pattern = vm.heap.strings.to_rust_string_lossy(data.source);
    let flags = vm.heap.strings.to_rust_string_lossy(data.flags);
    let text = to_text(vm, arg(args, 0))?;
    let matched = REGEXP_CACHE
        .with(|cell| cached_regexp_find(&mut cell.borrow_mut(), pattern, flags, &text))?;
    Ok(if matched { TRUE } else { FALSE })
}

fn regexp_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let pattern = if arg(args, 0).is_undefined() {
        StringId::EMPTY
    } else {
        to_str(vm, arg(args, 0))?
    };
    let flags = if arg(args, 1).is_undefined() {
        StringId::EMPTY
    } else {
        to_str(vm, arg(args, 1))?
    };
    with_roots(vm, |vm| {
        let raw = vm.heap.regexps.alloc_raw(crate::heap::RegExpData {
            source: pattern,
            flags,
            flags_bits: 0,
        });
        let mut header = ObjHeader::new(ObjectKind::RegExp);
        header.proto = vm.intrinsics.regexp_proto;
        header.payload = u64::from(raw);
        let id = vm.rooted_alloc_object(SlabClass::Class0, header);
        Ok(Value::from_object(id))
    })
}

fn alloc_buffer(vm: &mut Vm, bytes: usize) -> ObjectId {
    let raw = vm.heap.array_buffers.alloc_raw(ArrayBufferData {
        bytes: vec![0u8; bytes],
        detached: false,
    });
    let mut header = ObjHeader::new(ObjectKind::ArrayBuffer);
    header.proto = vm.intrinsics.array_buffer_proto;
    header.payload = u64::from(raw);
    vm.rooted_alloc_object(SlabClass::Class0, header)
}

fn alloc_typed(
    vm: &mut Vm,
    buffer: ObjectId,
    byte_offset: u32,
    length: u32,
    kind: u8,
    proto: Option<ObjectId>,
) -> ObjectId {
    let raw = vm.heap.typed_arrays.alloc_raw(TypedArrayData {
        buffer: Some(buffer),
        byte_offset,
        length,
        kind,
    });
    let mut header = ObjHeader::new(ObjectKind::TypedArray);
    header.proto = proto;
    header.payload = u64::from(raw);
    vm.rooted_alloc_object(SlabClass::Class0, header)
}

fn make_typed_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    kind: u8,
    proto: Option<ObjectId>,
) -> R<Value> {
    with_roots(vm, |vm| {
        let source = arg(args, 0);
        vm.root_temp(source);
        let size = typed_elem_size(kind).max(1);
        if let Some(buffer_id) = source
            .as_object()
            .filter(|id| vm.heap.kind_of(*id) == ObjectKind::ArrayBuffer)
        {
            let header = vm.heap.header(buffer_id);
            let total = vm
                .heap
                .array_buffers
                .get_raw(header.payload as u32)
                .map_or(0, |data| data.bytes.len());
            let offset = if args.len() > 1 && !args[1].is_undefined() {
                to_num(vm, args[1])? as u32
            } else {
                0
            };
            let length = if args.len() > 2 && !args[2].is_undefined() {
                to_num(vm, args[2])? as u32
            } else {
                (total.saturating_sub(offset as usize) / size) as u32
            };
            let view = alloc_typed(vm, buffer_id, offset, length, kind, proto);
            return Ok(Value::from_object(view));
        }
        if let Some(array_id) = source
            .as_object()
            .filter(|id| vm.heap.kind_of(*id) == ObjectKind::Array)
        {
            let length = array_len(vm, array_id);
            let buffer = alloc_buffer(vm, length as usize * size);
            vm.root_temp(Value::from_object(buffer));
            let view = alloc_typed(vm, buffer, 0, length, kind, proto);
            let view_value = Value::from_object(view);
            vm.root_temp(view_value);
            for index in 0..length {
                let value = array_get(vm, array_id, index);
                set_element(
                    vm,
                    host,
                    view_value,
                    Value::from_i32(index as i32),
                    value,
                    false,
                )?;
            }
            return Ok(view_value);
        }
        let length = if source.is_undefined() {
            0
        } else {
            let number = to_num(vm, source)?;
            if !number.is_finite() || number < 0.0 {
                return Err(err(ErrorKind::RangeError, "invalid typed array length"));
            }
            number.trunc() as u32
        };
        let buffer = alloc_buffer(vm, length as usize * size);
        vm.root_temp(Value::from_object(buffer));
        let view = alloc_typed(vm, buffer, 0, length, kind, proto);
        Ok(Value::from_object(view))
    })
}

macro_rules! typed_ctor_fn {
    ($name:ident, $kind:expr, $proto:ident) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> R<Value> {
            let proto = vm.intrinsics.$proto;
            make_typed_array(vm, host, args, $kind, proto)
        }
    };
}

typed_ctor_fn!(uint8_array_ctor, TYPED_UINT8, uint8_array_proto);
typed_ctor_fn!(int32_array_ctor, TYPED_INT32, int32_array_proto);
typed_ctor_fn!(uint32_array_ctor, TYPED_UINT32, uint32_array_proto);
typed_ctor_fn!(float64_array_ctor, TYPED_FLOAT64, float64_array_proto);

fn array_buffer_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let length = if args.is_empty() {
        0
    } else {
        let number = to_num(vm, args[0])?;
        if !number.is_finite() || number < 0.0 {
            return Err(err(ErrorKind::RangeError, "invalid ArrayBuffer length"));
        }
        number.trunc() as usize
    };
    with_roots(vm, |vm| {
        let id = alloc_buffer(vm, length);
        Ok(Value::from_object(id))
    })
}

fn dataview_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    let Some(buffer_id) = source
        .as_object()
        .filter(|id| vm.heap.kind_of(*id) == ObjectKind::ArrayBuffer)
    else {
        return Err(err(
            ErrorKind::TypeError,
            "DataView requires an ArrayBuffer",
        ));
    };
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let header = vm.heap.header(buffer_id);
        let total = vm
            .heap
            .array_buffers
            .get_raw(header.payload as u32)
            .map_or(0, |data| data.bytes.len()) as u32;
        let proto = vm.intrinsics.data_view_proto;
        let view = alloc_typed(vm, buffer_id, 0, total, TYPED_DATA_VIEW, proto);
        Ok(Value::from_object(view))
    })
}

fn dataview_get_i32(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let buffer = dataview_buffer(vm, this)?;
    let start = dataview_offset(vm, args)?;
    let little = args.len() > 2 && !args[2].is_undefined() && to_bool(vm, args[2]);
    let header = vm.heap.header(buffer);
    let Some(data) = vm.heap.array_buffers.get_raw(header.payload as u32) else {
        return Err(err(ErrorKind::TypeError, "invalid ArrayBuffer"));
    };
    let Some(bytes) = data.bytes.get(start..start + 4) else {
        return Err(err(ErrorKind::RangeError, "DataView offset out of range"));
    };
    let raw = [bytes[0], bytes[1], bytes[2], bytes[3]];
    let value = if little {
        i32::from_le_bytes(raw)
    } else {
        i32::from_be_bytes(raw)
    };
    Ok(Value::from_i32(value))
}

fn dataview_set_i32(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let start = dataview_offset(vm, args)?;
    let little = args.len() > 3 && !args[3].is_undefined() && to_bool(vm, args[3]);
    let value = to_i32(vm, arg(args, 1))?;
    let buffer = dataview_buffer(vm, this)?;
    let header = vm.heap.header(buffer);
    let Some(data) = vm.heap.array_buffers.get_raw_mut(header.payload as u32) else {
        return Err(err(ErrorKind::TypeError, "invalid ArrayBuffer"));
    };
    let Some(target) = data.bytes.get_mut(start..start + 4) else {
        return Err(err(ErrorKind::RangeError, "DataView offset out of range"));
    };
    let raw = if little {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    };
    target.copy_from_slice(&raw);
    Ok(Value::UNDEFINED)
}

/// Installs the minimal core realm and returns the intrinsic prototype table.
pub(crate) fn install(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Intrinsics, crate::error::JsError> {
    let base = vm.enter_roots();
    let object_proto = alloc_proto(vm, None);
    let function_proto = alloc_proto(vm, Some(object_proto));
    let array_proto = alloc_proto(vm, Some(object_proto));
    let string_proto = alloc_proto(vm, Some(object_proto));
    let number_proto = alloc_proto(vm, Some(object_proto));
    let boolean_proto = alloc_proto(vm, Some(object_proto));
    let error_proto = alloc_proto(vm, Some(object_proto));
    let type_error_proto = alloc_proto(vm, Some(error_proto));
    let range_error_proto = alloc_proto(vm, Some(error_proto));
    let reference_error_proto = alloc_proto(vm, Some(error_proto));
    let syntax_error_proto = alloc_proto(vm, Some(error_proto));
    let eval_error_proto = alloc_proto(vm, Some(error_proto));
    let uri_error_proto = alloc_proto(vm, Some(error_proto));
    let regexp_proto = alloc_proto(vm, Some(object_proto));
    let bigint_proto = alloc_proto(vm, Some(object_proto));
    let array_buffer_proto = alloc_proto(vm, Some(object_proto));
    let typed_array_proto = alloc_proto(vm, Some(object_proto));
    let uint8_array_proto = alloc_proto(vm, Some(typed_array_proto));
    let uint32_array_proto = alloc_proto(vm, Some(typed_array_proto));
    let int32_array_proto = alloc_proto(vm, Some(typed_array_proto));
    let float64_array_proto = alloc_proto(vm, Some(typed_array_proto));
    let data_view_proto = alloc_proto(vm, Some(object_proto));
    let intrinsics = Intrinsics {
        object_proto: Some(object_proto),
        function_proto: Some(function_proto),
        array_proto: Some(array_proto),
        string_proto: Some(string_proto),
        number_proto: Some(number_proto),
        boolean_proto: Some(boolean_proto),
        error_proto: Some(error_proto),
        type_error_proto: Some(type_error_proto),
        range_error_proto: Some(range_error_proto),
        reference_error_proto: Some(reference_error_proto),
        syntax_error_proto: Some(syntax_error_proto),
        eval_error_proto: Some(eval_error_proto),
        uri_error_proto: Some(uri_error_proto),
        regexp_proto: Some(regexp_proto),
        bigint_proto: Some(bigint_proto),
        array_buffer_proto: Some(array_buffer_proto),
        typed_array_proto: Some(typed_array_proto),
        uint8_array_proto: Some(uint8_array_proto),
        uint32_array_proto: Some(uint32_array_proto),
        int32_array_proto: Some(int32_array_proto),
        float64_array_proto: Some(float64_array_proto),
        data_view_proto: Some(data_view_proto),
        ..Intrinsics::default()
    };
    vm.intrinsics = intrinsics;
    super::install::install_global_object(vm, object_proto);

    let obj_proto_value = Value::from_object(object_proto);
    let arr_proto_value = Value::from_object(array_proto);
    let str_proto_value = Value::from_object(string_proto);
    let fn_proto_value = Value::from_object(function_proto);
    let regexp_proto_value = Value::from_object(regexp_proto);
    let dataview_proto_value = Value::from_object(data_view_proto);

    let undefined_atom = vm.atoms.intern("undefined");
    vm.declare_global(undefined_atom, Value::UNDEFINED, true);
    let nan_atom = vm.atoms.intern("NaN");
    vm.declare_global(nan_atom, Value::from_f64(f64::NAN), true);
    let infinity_atom = vm.atoms.intern("Infinity");
    vm.declare_global(infinity_atom, Value::from_f64(f64::INFINITY), true);

    let object_ctor_value = ctor(vm, host, "Object", super::object_ctor, Some(object_proto));
    method(vm, host, object_ctor_value, "create", super::object_create);
    method(vm, host, object_ctor_value, "keys", super::object_keys);
    method(vm, host, object_ctor_value, "assign", super::object_assign);
    method(
        vm,
        host,
        obj_proto_value,
        "hasOwnProperty",
        super::has_own_property,
    );
    method(
        vm,
        host,
        obj_proto_value,
        "toString",
        super::object_to_string,
    );

    ctor(
        vm,
        host,
        "Function",
        super::function_ctor,
        Some(function_proto),
    );
    method(vm, host, fn_proto_value, "call", super::function_call);
    method(vm, host, fn_proto_value, "apply", super::function_apply);

    let array_ctor_value = ctor(vm, host, "Array", array_ctor, Some(array_proto));
    method(vm, host, array_ctor_value, "isArray", array_is_array);
    method(vm, host, arr_proto_value, "push", array_push);
    method(vm, host, arr_proto_value, "pop", array_pop);
    method(vm, host, arr_proto_value, "slice", array_slice);
    method(vm, host, arr_proto_value, "join", array_join);
    method(vm, host, arr_proto_value, "map", array_map);
    method(vm, host, arr_proto_value, "reduce", array_reduce);
    method(vm, host, arr_proto_value, "indexOf", array_index_of);
    method(vm, host, arr_proto_value, "splice", array_splice);
    method(vm, host, arr_proto_value, "sort", array_sort);

    ctor(
        vm,
        host,
        "Boolean",
        super::boolean_ctor,
        Some(boolean_proto),
    );
    ctor(vm, host, "Number", super::number_ctor, Some(number_proto));
    let string_ctor_value = ctor(vm, host, "String", super::string_ctor, Some(string_proto));
    method(
        vm,
        host,
        string_ctor_value,
        "fromCharCode",
        super::string_from_char_code,
    );
    method(
        vm,
        host,
        str_proto_value,
        "charCodeAt",
        super::string_char_code_at,
    );
    method(vm, host, str_proto_value, "slice", super::string_slice);
    method(vm, host, str_proto_value, "indexOf", super::string_index_of);
    method(vm, host, str_proto_value, "split", super::string_split);
    ctor(vm, host, "BigInt", super::bigint_ctor, Some(bigint_proto));

    let math = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        Some(object_proto),
    );
    let math_value = Value::from_object(math);
    vm.root_temp(math_value);
    set_prop(
        vm,
        host,
        math_value,
        "PI",
        Value::from_f64(core::f64::consts::PI),
    );
    method(vm, host, math_value, "floor", super::math_floor);
    method(vm, host, math_value, "ceil", super::math_ceil);
    method(vm, host, math_value, "abs", super::math_abs);
    method(vm, host, math_value, "sqrt", super::math_sqrt);
    method(vm, host, math_value, "sin", super::math_sin);
    method(vm, host, math_value, "cos", super::math_cos);
    method(vm, host, math_value, "round", super::math_round);
    method(vm, host, math_value, "pow", super::math_pow);
    method(vm, host, math_value, "min", super::math_min);
    method(vm, host, math_value, "max", super::math_max);
    method(vm, host, math_value, "imul", super::math_imul);
    method(vm, host, math_value, "clz32", super::math_clz32);
    let math_atom = vm.atoms.intern("Math");
    vm.declare_global(math_atom, math_value, true);

    ctor(vm, host, "Error", super::error_ctor, Some(error_proto));
    ctor(
        vm,
        host,
        "TypeError",
        super::type_error_ctor,
        Some(type_error_proto),
    );
    ctor(
        vm,
        host,
        "RangeError",
        super::range_error_ctor,
        Some(range_error_proto),
    );
    ctor(
        vm,
        host,
        "ReferenceError",
        super::reference_error_ctor,
        Some(reference_error_proto),
    );
    ctor(
        vm,
        host,
        "SyntaxError",
        super::syntax_error_ctor,
        Some(syntax_error_proto),
    );
    ctor(
        vm,
        host,
        "EvalError",
        super::eval_error_ctor,
        Some(eval_error_proto),
    );
    ctor(
        vm,
        host,
        "URIError",
        super::uri_error_ctor,
        Some(uri_error_proto),
    );

    ctor(vm, host, "RegExp", regexp_ctor, Some(regexp_proto));
    method(vm, host, regexp_proto_value, "test", regexp_test);

    ctor(
        vm,
        host,
        "ArrayBuffer",
        array_buffer_ctor,
        Some(array_buffer_proto),
    );
    ctor(
        vm,
        host,
        "Uint8Array",
        uint8_array_ctor,
        Some(uint8_array_proto),
    );
    ctor(
        vm,
        host,
        "Int32Array",
        int32_array_ctor,
        Some(int32_array_proto),
    );
    ctor(
        vm,
        host,
        "Uint32Array",
        uint32_array_ctor,
        Some(uint32_array_proto),
    );
    ctor(
        vm,
        host,
        "Float64Array",
        float64_array_ctor,
        Some(float64_array_proto),
    );
    ctor(vm, host, "DataView", dataview_ctor, Some(data_view_proto));
    method(vm, host, dataview_proto_value, "getInt32", dataview_get_i32);
    method(vm, host, dataview_proto_value, "setInt32", dataview_set_i32);

    global_fn(vm, "isNaN", super::is_nan);
    global_fn(vm, "isFinite", super::is_finite);
    global_fn(vm, "parseInt", super::parse_int);
    global_fn(vm, "parseFloat", super::parse_float);
    global_fn(vm, "eval", super::install::global_eval);

    vm.exit_roots(base);
    Ok(intrinsics)
}
