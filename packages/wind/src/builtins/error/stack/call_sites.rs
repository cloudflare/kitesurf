// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Error.prepareStackTrace`: the format hook and the CallSite objects it receives.

use core::fmt::Write as _;
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::builtins::generator::slots::hidden_slot_atom;
use crate::builtins::object::{define_data, element_value, own_entry, set_function_meta};
use crate::builtins::{FALSE, R, TRUE, alloc_proto, err, fresh_object, sval, to_text, with_roots};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{
    NativeFnPtr, Vm, array_from_values, get_property, is_callable,
    property_cold::define_hidden_slot,
};

use super::FrameInfo;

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
#[optimize(size)]
pub(super) fn prepare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    error: Value,
    frames: Vec<FrameInfo>,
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
    let value = outcome?;
    restored?;
    Ok(Some(value))
}

#[optimize(size)]
fn call_site_array(vm: &mut Vm, ctor_id: ObjectId, rows: Vec<FrameInfo>) -> R<Value> {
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

#[optimize(size)]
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

#[optimize(size)]
fn call_site_value(vm: &mut Vm, proto: ObjectId, row: FrameInfo) -> R<Value> {
    let name = row.name.map_or(Value::NULL, |name| sval(vm, &name));
    vm.root_temp(name);
    let url = row.url.map_or(Value::UNDEFINED, |url| sval(vm, &url));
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

#[optimize(size)]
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

enum MethodValue {
    Field(u32),
    Null,
    Undefined,
    EmptyString,
    True,
    False,
    ToString,
}

#[optimize(size)]
fn method_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    method: &str,
    kind: MethodValue,
) -> R<Value> {
    let fields = receiver_fields(vm, this, method)?;
    match kind {
        MethodValue::Field(index) => {
            Ok(element_value(vm, fields, index).unwrap_or(Value::UNDEFINED))
        }
        MethodValue::Null => Ok(Value::NULL),
        MethodValue::Undefined => Ok(Value::UNDEFINED),
        MethodValue::EmptyString => Ok(Value::from_string(StringId::EMPTY)),
        MethodValue::True => Ok(TRUE),
        MethodValue::False => Ok(FALSE),
        MethodValue::ToString => call_site_text(vm, host, fields),
    }
}

#[optimize(size)]
fn call_site_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, fields: ObjectId) -> R<Value> {
    let read = |index| element_value(vm, fields, index).unwrap_or(Value::UNDEFINED);
    let name_value = read(FUNCTION_NAME);
    let url_value = read(URL);
    let line_value = read(LINE);
    let column_value = read(COLUMN);
    let construct = read(IS_CONSTRUCTOR) == TRUE;
    let name = name_value
        .is_string()
        .then(|| to_text(vm, host, name_value))
        .transpose()?;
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

macro_rules! call_site_methods {
    ($($func:ident => $name:literal, $value:expr;)*) => {
        $(
            #[optimize(size)]
            fn $func(
                vm: &mut Vm,
                host: &mut dyn HostHooks<Vm>,
                this: Value,
                _args: &[Value],
            ) -> R<Value> {
                method_result(vm, host, this, $name, $value)
            }
        )*
        const METHODS: &[(&str, NativeFnPtr)] = &[$(($name, $func)),*];
    };
}

call_site_methods! {
    get_function_name => "getFunctionName", MethodValue::Field(FUNCTION_NAME);
    get_type_name => "getTypeName", MethodValue::Null;
    get_method_name => "getMethodName", MethodValue::Null;
    get_file_name => "getFileName", MethodValue::Field(URL);
    get_script_name_or_source_url => "getScriptNameOrSourceURL", MethodValue::Field(URL);
    get_line_number => "getLineNumber", MethodValue::Field(LINE);
    get_column_number => "getColumnNumber", MethodValue::Field(COLUMN);
    get_position => "getPosition", MethodValue::Field(BYTE_OFFSET);
    get_enclosing_line_number => "getEnclosingLineNumber", MethodValue::Field(LINE);
    get_enclosing_column_number => "getEnclosingColumnNumber", MethodValue::Field(COLUMN);
    get_eval_origin => "getEvalOrigin", MethodValue::Undefined;
    get_this => "getThis", MethodValue::Undefined;
    get_function => "getFunction", MethodValue::Undefined;
    get_promise_index => "getPromiseIndex", MethodValue::Null;
    get_script_hash => "getScriptHash", MethodValue::EmptyString;
    is_toplevel => "isToplevel", MethodValue::True;
    is_eval => "isEval", MethodValue::False;
    is_native => "isNative", MethodValue::False;
    is_async => "isAsync", MethodValue::False;
    is_promise_all => "isPromiseAll", MethodValue::False;
    is_constructor_call => "isConstructor", MethodValue::Field(IS_CONSTRUCTOR);
    call_site_to_string => "toString", MethodValue::ToString;
}

#[cfg(test)]
#[path = "call_sites_tests.rs"]
mod tests;
