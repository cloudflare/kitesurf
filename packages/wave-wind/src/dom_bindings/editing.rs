// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lazily initialized Document editing commands (`execCommand` and `queryCommand*`) backed by
//! the patched WPT `editing/include/implementation.js` factory shared with `dom-shim`.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{Vm, is_callable};

use super::document_nodes::doc_is_main;
use super::helpers::{
    arg, arg_bool, arg_str, bool_of, get_internal, get_prop, set_internal, str_of, str_value,
};

use wave_wind_editing::EDITING_FACTORY_JS;

const EDITING_BIND_JS: &str = r##"(function(factory, doc) {
  var g = globalThis;
  var nodeConsts = {
    ELEMENT_NODE: 1,
    ATTRIBUTE_NODE: 2,
    TEXT_NODE: 3,
    CDATA_SECTION_NODE: 4,
    ENTITY_REFERENCE_NODE: 5,
    ENTITY_NODE: 6,
    PROCESSING_INSTRUCTION_NODE: 7,
    COMMENT_NODE: 8,
    DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10,
    DOCUMENT_FRAGMENT_NODE: 11,
    NOTATION_NODE: 12,
    DOCUMENT_POSITION_DISCONNECTED: 1,
    DOCUMENT_POSITION_PRECEDING: 2,
    DOCUMENT_POSITION_FOLLOWING: 4,
    DOCUMENT_POSITION_CONTAINS: 8,
    DOCUMENT_POSITION_CONTAINED_BY: 16,
    DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32,
  };
  var getSel = function() {
    return typeof doc.getSelection === "function"
      ? doc.getSelection()
      : (typeof g.getSelection === "function" ? g.getSelection() : null);
  };
  var safeStyle = function(el) {
    if (!el || el.nodeType !== 1 || typeof g.getComputedStyle !== "function") {
      return {};
    }
    try {
      return g.getComputedStyle(el) || {};
    } catch (e) {
      return {};
    }
  };
  return factory(doc, getSel, safeStyle, nodeConsts);
})"##;

fn editing_factory(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let atom = vm.intern("__ks_editing_factory");
    if let Some(binding) = vm.global_binding(atom)
        && is_callable(vm, binding.value)
    {
        return Ok(binding.value);
    }
    let factory = vm.eval_source(EDITING_FACTORY_JS, host)?;
    vm.declare_global(atom, factory, true);
    Ok(factory)
}

fn editing_binder(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let atom = vm.intern("__ks_editing_binder");
    if let Some(binding) = vm.global_binding(atom)
        && is_callable(vm, binding.value)
    {
        return Ok(binding.value);
    }
    let binder = vm.eval_source(EDITING_BIND_JS, host)?;
    vm.declare_global(atom, binder, true);
    Ok(binder)
}

fn editing_engine_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc: Value,
) -> Result<Value, JsError> {
    if let Some(existing) = get_internal(vm, host, doc, "__ks_editing_engine")
        && existing.is_object()
    {
        return Ok(existing);
    }
    let factory = editing_factory(vm, host)?;
    let binder = editing_binder(vm, host)?;
    let engine = vm.call_value(binder, Value::UNDEFINED, &[factory, doc], host)?;
    set_internal(vm, host, doc, "__ks_editing_engine", engine);
    Ok(engine)
}

fn call_editing_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc: Value,
    method: &str,
    call_args: &[Value],
) -> Result<Value, JsError> {
    let engine = editing_engine_for(vm, host, doc)?;
    let func = get_prop(vm, host, engine, method)?;
    if !is_callable(vm, func) {
        return Ok(Value::FALSE);
    }
    vm.call_value(func, engine, call_args, host)
}

fn call_editing_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc: Value,
    method: &str,
    call_args: &[Value],
) -> Result<Value, JsError> {
    match call_editing_method(vm, host, doc, method, call_args) {
        Ok(val) => Ok(if bool_of(vm, val) {
            Value::TRUE
        } else {
            Value::FALSE
        }),
        Err(_) => Ok(Value::FALSE),
    }
}

pub(super) fn doc_exec_command(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let cmd_str = arg_str(vm, host, args, 0);
    let cmd = str_value(vm, &cmd_str);
    let show_ui = if arg_bool(vm, args, 1) {
        Value::TRUE
    } else {
        Value::FALSE
    };
    let val = if args.get(2).is_some_and(|v| !v.is_undefined()) {
        let val_str = arg_str(vm, host, args, 2);
        str_value(vm, &val_str)
    } else {
        str_value(vm, "")
    };
    call_editing_bool(vm, host, this, "execCommand", &[cmd, show_ui, val])
}

pub(super) fn doc_query_command_supported(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let cmd_str = arg_str(vm, host, args, 0);
    let cmd = str_value(vm, &cmd_str);
    call_editing_bool(vm, host, this, "queryCommandSupported", &[cmd])
}

pub(super) fn doc_query_command_enabled(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let cmd_str = arg_str(vm, host, args, 0);
    let cmd = str_value(vm, &cmd_str);
    call_editing_bool(vm, host, this, "queryCommandEnabled", &[cmd])
}

pub(super) fn doc_query_command_indeterm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let cmd_str = arg_str(vm, host, args, 0);
    let cmd = str_value(vm, &cmd_str);
    call_editing_bool(vm, host, this, "queryCommandIndeterm", &[cmd])
}

pub(super) fn doc_query_command_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let cmd_str = arg_str(vm, host, args, 0);
    let cmd = str_value(vm, &cmd_str);
    call_editing_bool(vm, host, this, "queryCommandState", &[cmd])
}

pub(super) fn doc_query_command_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(str_value(vm, ""));
    }
    let cmd = if arg(args, 0).is_undefined() {
        str_value(vm, "undefined")
    } else {
        let cmd_str = arg_str(vm, host, args, 0);
        str_value(vm, &cmd_str)
    };
    match call_editing_method(vm, host, this, "queryCommandValue", &[cmd]) {
        Ok(val) => {
            let text = str_of(vm, host, val);
            Ok(str_value(vm, &text))
        }
        Err(_) => Ok(str_value(vm, "")),
    }
}
