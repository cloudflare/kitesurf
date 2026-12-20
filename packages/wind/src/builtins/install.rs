// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Central installer invoking all extended ECMA-262 builtin modules.

use crate::error::JsError;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::{Intrinsics, Realm};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

use super::{R, arg, fresh_object, set_prop, sval, to_str, with_roots};

/// Installs the bootstrap and extended builtins and returns realm intrinsics.
pub fn install_bootstrap_realm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Intrinsics, JsError> {
    let intrinsics = super::bootstrap::install(vm, host)?;
    Ok(install_all(vm, host, intrinsics))
}

/// Installs all extended builtin namespaces on top of the bootstrap realm.
pub fn install_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    intrinsics: Intrinsics,
) -> Intrinsics {
    let mut realm = Realm {
        vm: Vm::new(),
        intrinsics,
    };
    super::symbol::install_symbol_builtins(vm, &mut realm);
    super::object::install_object_builtins(vm, &mut realm);
    super::function::install_function_builtins(vm, &mut realm);
    super::error::install_error_builtins(vm, &mut realm);
    super::array::install_array_builtins(vm, &mut realm);
    super::number::install_number_builtins(vm, &mut realm);
    super::math::install_math_builtins(vm, &mut realm);
    super::bigint::install_bigint_builtins(vm, &mut realm);
    super::date::install_date_builtins(vm, &mut realm);
    super::json::install_json_builtins(vm, &mut realm);
    super::promise::install_promise_builtins(vm, &mut realm);
    super::generator::install_iterator_builtins(vm, &mut realm);
    super::collections::install_collections_builtins(vm, &mut realm);
    super::typed_array::install_typed_array_builtins(vm, &mut realm);
    super::string::install_string_builtins(vm, &mut realm);
    super::regexp::install_regexp_builtins_core(vm);
    super::proxy::install_proxy_builtins(vm, host);
    super::reflect::install_reflect_builtins(vm, host);
    super::console::install_console_builtins(vm, &mut realm);
    realm.intrinsics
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
        pub(super) fn $name(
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
