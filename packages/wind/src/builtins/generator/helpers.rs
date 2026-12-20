// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-constructible native wrappers for Iterator helper methods.

use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm};

fn call_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    hidden_name: &str,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(hidden_name);
    let Some(binding) = vm.global_binding(atom) else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "iterator implementation missing",
        ));
    };
    let func = binding.value;
    let base = vm.enter_roots();
    vm.root_temp(func);
    vm.root_temp(this);
    for &arg in args {
        vm.root_temp(arg);
    }
    let result = vm.call_value(func, this, args, host);
    vm.exit_roots(base);
    result
}

macro_rules! impl_wrapper {
    ($fn_name:ident, $impl_name:literal) => {
        fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            call_impl(vm, host, $impl_name, this, args)
        }
    };
}

impl_wrapper!(map, "__ks_iter_impl_map");
impl_wrapper!(filter, "__ks_iter_impl_filter");
impl_wrapper!(take, "__ks_iter_impl_take");
impl_wrapper!(drop, "__ks_iter_impl_drop");
impl_wrapper!(flat_map, "__ks_iter_impl_flatMap");
impl_wrapper!(reduce, "__ks_iter_impl_reduce");
impl_wrapper!(to_array, "__ks_iter_impl_toArray");
impl_wrapper!(for_each, "__ks_iter_impl_forEach");
impl_wrapper!(some, "__ks_iter_impl_some");
impl_wrapper!(every, "__ks_iter_impl_every");
impl_wrapper!(find, "__ks_iter_impl_find");
impl_wrapper!(includes, "__ks_iter_impl_includes");
impl_wrapper!(join, "__ks_iter_impl_join");
impl_wrapper!(chunks, "__ks_iter_impl_chunks");
impl_wrapper!(windows, "__ks_iter_impl_windows");
impl_wrapper!(from, "__ks_iter_impl_from");
impl_wrapper!(concat, "__ks_iter_impl_concat");
impl_wrapper!(zip, "__ks_iter_impl_zip");
impl_wrapper!(zip_keyed, "__ks_iter_impl_zipKeyed");

pub(super) fn install_iterator_natives(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    proto: Value,
    meta_fn: Value,
) -> Result<(), JsError> {
    let proto_methods: [(&str, NativeFnPtr, i32); 15] = [
        ("map", map, 1),
        ("filter", filter, 1),
        ("take", take, 1),
        ("drop", drop, 1),
        ("flatMap", flat_map, 1),
        ("reduce", reduce, 1),
        ("toArray", to_array, 0),
        ("forEach", for_each, 1),
        ("some", some, 1),
        ("every", every, 1),
        ("find", find, 1),
        ("includes", includes, 1),
        ("join", join, 1),
        ("chunks", chunks, 1),
        ("windows", windows, 1),
    ];
    let static_methods: [(&str, NativeFnPtr, i32); 4] = [
        ("from", from, 1),
        ("concat", concat, 0),
        ("zip", zip, 1),
        ("zipKeyed", zip_keyed, 1),
    ];
    for (target, entries) in [(proto, &proto_methods[..]), (iterator, &static_methods[..])] {
        for &(name, wrapper, length) in entries {
            let name_atom = vm.atoms.intern(name);
            let impl_value = crate::vm::get_property(vm, host, target, name_atom)?;
            let hidden_name = format!("__ks_iter_impl_{name}");
            let hidden_atom = vm.atoms.intern(&hidden_name);
            vm.declare_global(hidden_atom, impl_value, true);
            crate::builtins::method(vm, host, target, name, wrapper);
            let native = crate::vm::get_property(vm, host, target, name_atom)?;
            let name_value = crate::builtins::sval(vm, name);
            let base = vm.enter_roots();
            vm.root_temp(native);
            vm.root_temp(name_value);
            let outcome = vm.call_value(
                meta_fn,
                Value::UNDEFINED,
                &[native, name_value, Value::from_i32(length)],
                host,
            );
            vm.exit_roots(base);
            outcome?;
        }
    }
    Ok(())
}
