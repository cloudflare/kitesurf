// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Attribute reflection macros shared by element, form and anchor bindings.

macro_rules! attr_string_getter {
    ($fn_name:ident, $attr:literal) => {
        pub(super) fn $fn_name(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(attr_reflect_get(vm, node, $attr))
        }
    };
}
pub(super) use attr_string_getter;

macro_rules! attr_string_setter {
    ($fn_name:ident, $attr:literal) => {
        pub(super) fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            let value = str_of(vm, host, arg(args, 0));
            set_attr_raw(vm, node, $attr, &value);
            if $attr == "id" || $attr == "name" {
                sync_named_after_attr(vm, host, node);
            }
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use attr_string_setter;

macro_rules! bool_attr_getter {
    ($fn_name:ident, $attr:literal) => {
        pub(super) fn $fn_name(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(if attr_bool(vm, node, $attr) {
                Value::TRUE
            } else {
                Value::FALSE
            })
        }
    };
}
pub(super) use bool_attr_getter;

macro_rules! bool_attr_setter {
    ($fn_name:ident, $attr:literal) => {
        pub(super) fn $fn_name(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            let on = arg_bool(vm, args, 0);
            set_bool_attr(vm, node, $attr, on);
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use bool_attr_setter;
