// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Error.prepareStackTrace`: the format hook and the CallSite objects it receives.

use core::fmt::Write as _;

use crate::builtins::generator::slots::hidden_slot_atom;
use crate::builtins::object::{define_data, element_value, own_entry, set_function_meta};
use crate::builtins::{FALSE, R, TRUE, alloc_proto, err, fresh_object, sval, to_text, with_roots};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass, StackFrame};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{
    NativeFnPtr, Vm, array_from_values, get_property, is_callable,
    property_cold::define_hidden_slot,
};

use super::{FrameInfo, frame_infos};

const FORMATTING_SLOT: &str = "\0ksFormattingStack";
const PROTOTYPE_SLOT: &str = "\0ksCallSitePrototype";
const CALL_SITE_SLOT: &str = "\0ksCallSite";

const FUNCTION_NAME: u32 = 0;
const URL: u32 = 1;
const LINE: u32 = 2;
const COLUMN: u32 = 3;
const IS_CONSTRUCTOR: u32 = 4;
const BYTE_OFFSET: u32 = 5;

/// Calls `Error.prepareStackTrace` on the first read of an error's stack.
pub(super) fn prepare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    error: Value,
    frames: &[StackFrame],
) -> R<Option<Value>> {
    let Some(ctor_id) = vm.intrinsics.error_ctor else {
        return Ok(None);
    };
    let ctor = Value::from_object(ctor_id);
    let prepare_atom = vm.atoms.intern("prepareStackTrace");
    let hook = get_property(vm, host, ctor, prepare_atom)?;
    if !is_callable(vm, hook) {
        return Ok(None);
    }
    let formatting = hidden_slot_atom(vm, FORMATTING_SLOT);
    let active = own_entry(vm, ctor_id, formatting).map(|entry| entry.value);
    if active == Some(Value::TRUE) {
        return Ok(None);
    }
    let outcome = with_roots(vm, |vm| {
        vm.root_temp(error);
        vm.root_temp(hook);
        define_hidden_slot(vm, ctor_id, formatting, Value::TRUE)?;
        let sites = call_site_array(vm, ctor_id, frames)?;
        vm.root_temp(sites);
        vm.call_value(hook, ctor, &[error, sites], host)
    });
    let restored = define_hidden_slot(vm, ctor_id, formatting, Value::UNDEFINED);
    match outcome {
        Ok(value) => {
            restored?;
            Ok(Some(value))
        }
        Err(error) => Err(error),
    }
}

fn call_site_array(vm: &mut Vm, ctor_id: ObjectId, frames: &[StackFrame]) -> R<Value> {
    let rows: Vec<FrameInfo> = frame_infos(vm, frames).collect();
    with_roots(vm, |vm| {
        let proto = call_site_prototype(vm, ctor_id)?;
        vm.root_temp(Value::from_object(proto));
        let mut sites = Vec::with_capacity(rows.len());
        for row in rows {
            let site = call_site_value(vm, proto, row)?;
            vm.root_temp(site);
            sites.push(site);
        }
        Ok(array_from_values(vm, &sites))
    })
}

fn call_site_prototype(vm: &mut Vm, ctor_id: ObjectId) -> R<ObjectId> {
    let prototype_atom = hidden_slot_atom(vm, PROTOTYPE_SLOT);
    if let Some(proto) =
        own_entry(vm, ctor_id, prototype_atom).and_then(|entry| entry.value.as_object())
    {
        return Ok(proto);
    }
    let proto = alloc_proto(vm, vm.intrinsics.object_proto);
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
    let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    for &(name, func) in METHODS {
        let atom = vm.atoms.intern(name);
        let native = vm.register_native(atom, func);
        vm.root_temp(native);
        set_function_meta(vm, native, name, 0);
        let _ = define_data(vm, proto, atom, native, flags);
    }
    define_hidden_slot(vm, ctor_id, prototype_atom, proto_value)?;
    Ok(proto)
}

fn call_site_value(vm: &mut Vm, proto: ObjectId, row: FrameInfo) -> R<Value> {
    let name = match row.name {
        Some(name) => sval(vm, &name),
        None => Value::NULL,
    };
    vm.root_temp(name);
    let url = match row.url {
        Some(url) => sval(vm, &url),
        None => Value::UNDEFINED,
    };
    vm.root_temp(url);
    let values = [
        name,
        url,
        Value::from_number(row.line as f64),
        Value::from_number(row.column as f64),
        if row.construct { TRUE } else { FALSE },
        Value::from_u32(row.offset),
    ];
    let fields = array_from_values(vm, &values);
    vm.root_temp(fields);
    let site = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        Some(proto),
    );
    let site_value = Value::from_object(site);
    vm.root_temp(site_value);
    let slot_atom = hidden_slot_atom(vm, CALL_SITE_SLOT);
    define_hidden_slot(vm, site, slot_atom, fields)?;
    Ok(site_value)
}

fn receiver_fields(vm: &mut Vm, this: Value, method: &str) -> R<ObjectId> {
    let atom = hidden_slot_atom(vm, CALL_SITE_SLOT);
    let fields = this
        .as_object()
        .and_then(|id| own_entry(vm, id, atom))
        .map(|entry| entry.value)
        .and_then(Value::as_object)
        .filter(|&id| vm.heap.header(id).kind == ObjectKind::Array);
    fields.ok_or_else(|| {
        err(
            ErrorKind::TypeError,
            &format!("CallSite method {method} expects CallSite as receiver"),
        )
    })
}

fn field(vm: &mut Vm, this: Value, index: u32, method: &str) -> R<Value> {
    let fields = receiver_fields(vm, this, method)?;
    Ok(element_value(vm, fields, index).unwrap_or(Value::UNDEFINED))
}

fn constant(vm: &mut Vm, this: Value, value: Value, method: &str) -> R<Value> {
    receiver_fields(vm, this, method)?;
    Ok(value)
}

macro_rules! field_method {
    ($func:ident, $name:literal, $index:expr) => {
        fn $func(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> R<Value> {
            field(vm, this, $index, $name)
        }
    };
}

macro_rules! constant_method {
    ($func:ident, $name:literal, $value:expr) => {
        fn $func(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> R<Value> {
            constant(vm, this, $value, $name)
        }
    };
}

field_method!(get_function_name, "getFunctionName", FUNCTION_NAME);
field_method!(get_file_name, "getFileName", URL);
field_method!(
    get_script_name_or_source_url,
    "getScriptNameOrSourceURL",
    URL
);
field_method!(get_line_number, "getLineNumber", LINE);
field_method!(get_column_number, "getColumnNumber", COLUMN);
field_method!(get_position, "getPosition", BYTE_OFFSET);
field_method!(get_enclosing_line_number, "getEnclosingLineNumber", LINE);
field_method!(
    get_enclosing_column_number,
    "getEnclosingColumnNumber",
    COLUMN
);
field_method!(is_constructor_call, "isConstructor", IS_CONSTRUCTOR);

constant_method!(get_type_name, "getTypeName", Value::NULL);
constant_method!(get_method_name, "getMethodName", Value::NULL);
constant_method!(get_eval_origin, "getEvalOrigin", Value::UNDEFINED);
constant_method!(get_this, "getThis", Value::UNDEFINED);
constant_method!(get_function, "getFunction", Value::UNDEFINED);
constant_method!(get_promise_index, "getPromiseIndex", Value::NULL);
constant_method!(
    get_script_hash,
    "getScriptHash",
    Value::from_string(StringId::EMPTY)
);
constant_method!(is_toplevel, "isToplevel", TRUE);
constant_method!(is_eval, "isEval", FALSE);
constant_method!(is_native, "isNative", FALSE);
constant_method!(is_async, "isAsync", FALSE);
constant_method!(is_promise_all, "isPromiseAll", FALSE);

fn call_site_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let fields = receiver_fields(vm, this, "toString")?;
    let read = |index| element_value(vm, fields, index).unwrap_or(Value::UNDEFINED);
    let name_value = read(FUNCTION_NAME);
    let url_value = read(URL);
    let line_value = read(LINE);
    let column_value = read(COLUMN);
    let construct = read(IS_CONSTRUCTOR) == TRUE;
    let name = if name_value.is_string() {
        Some(to_text(vm, host, name_value)?)
    } else {
        None
    };
    let url = if url_value.is_undefined() {
        "<anonymous>".to_owned()
    } else {
        to_text(vm, host, url_value)?
    };
    let line = to_text(vm, host, line_value)?;
    let column = to_text(vm, host, column_value)?;
    let mut text = String::new();
    if let Some(name) = &name {
        if construct {
            text.push_str("new ");
        }
        text.push_str(name);
        text.push_str(" (");
    }
    let _ = write!(text, "{url}:{line}:{column}");
    if name.is_some() {
        text.push(')');
    }
    Ok(sval(vm, &text))
}

const METHODS: &[(&str, NativeFnPtr)] = &[
    ("getFunctionName", get_function_name),
    ("getTypeName", get_type_name),
    ("getMethodName", get_method_name),
    ("getFileName", get_file_name),
    ("getScriptNameOrSourceURL", get_script_name_or_source_url),
    ("getLineNumber", get_line_number),
    ("getColumnNumber", get_column_number),
    ("getPosition", get_position),
    ("getEnclosingLineNumber", get_enclosing_line_number),
    ("getEnclosingColumnNumber", get_enclosing_column_number),
    ("getEvalOrigin", get_eval_origin),
    ("getThis", get_this),
    ("getFunction", get_function),
    ("getPromiseIndex", get_promise_index),
    ("getScriptHash", get_script_hash),
    ("isToplevel", is_toplevel),
    ("isEval", is_eval),
    ("isNative", is_native),
    ("isAsync", is_async),
    ("isPromiseAll", is_promise_all),
    ("isConstructor", is_constructor_call),
    ("toString", call_site_to_string),
];

#[cfg(test)]
#[path = "call_sites_tests.rs"]
mod tests;
