// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal realm bootstrap: intrinsic prototypes, order-pinned globals, and install.

use super::{R, alloc_proto, ctor, fresh_object, global_fn, method, set_prop};
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;

#[optimize(size)]
pub(super) fn bootstrap_placeholder(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    unreachable!("bootstrap placeholder must be overwritten by install_all")
}

/// Installs the minimal core realm and returns the intrinsic prototype table.
#[inline(never)]
#[optimize(size)]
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
    let str_proto_value = Value::from_object(string_proto);
    let fn_proto_value = Value::from_object(function_proto);
    let regexp_proto_value = Value::from_object(regexp_proto);

    let undefined_atom = vm.atoms.intern("undefined");
    vm.declare_global(undefined_atom, Value::UNDEFINED, true);
    let nan_atom = vm.atoms.intern("NaN");
    vm.declare_global(nan_atom, Value::from_f64(f64::NAN), true);
    let infinity_atom = vm.atoms.intern("Infinity");
    vm.declare_global(infinity_atom, Value::from_f64(f64::INFINITY), true);

    ctor(
        vm,
        host,
        "Object",
        bootstrap_placeholder,
        Some(object_proto),
    );
    method(
        vm,
        host,
        obj_proto_value,
        "hasOwnProperty",
        bootstrap_placeholder,
    );
    method(vm, host, obj_proto_value, "toString", bootstrap_placeholder);

    ctor(
        vm,
        host,
        "Function",
        bootstrap_placeholder,
        Some(function_proto),
    );
    method(vm, host, fn_proto_value, "call", bootstrap_placeholder);
    method(vm, host, fn_proto_value, "apply", bootstrap_placeholder);

    ctor(
        vm,
        host,
        "Array",
        super::array::array_ctor,
        Some(array_proto),
    );

    ctor(
        vm,
        host,
        "Boolean",
        bootstrap_placeholder,
        Some(boolean_proto),
    );
    ctor(
        vm,
        host,
        "Number",
        bootstrap_placeholder,
        Some(number_proto),
    );
    ctor(
        vm,
        host,
        "String",
        bootstrap_placeholder,
        Some(string_proto),
    );
    method(
        vm,
        host,
        str_proto_value,
        "charCodeAt",
        bootstrap_placeholder,
    );
    method(vm, host, str_proto_value, "slice", bootstrap_placeholder);
    method(vm, host, str_proto_value, "indexOf", bootstrap_placeholder);
    method(vm, host, str_proto_value, "split", bootstrap_placeholder);
    ctor(
        vm,
        host,
        "BigInt",
        bootstrap_placeholder,
        Some(bigint_proto),
    );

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
    method(vm, host, math_value, "floor", bootstrap_placeholder);
    method(vm, host, math_value, "ceil", bootstrap_placeholder);
    method(vm, host, math_value, "abs", bootstrap_placeholder);
    method(vm, host, math_value, "sqrt", bootstrap_placeholder);
    method(vm, host, math_value, "sin", bootstrap_placeholder);
    method(vm, host, math_value, "cos", bootstrap_placeholder);
    method(vm, host, math_value, "round", bootstrap_placeholder);
    method(vm, host, math_value, "pow", bootstrap_placeholder);
    method(vm, host, math_value, "min", bootstrap_placeholder);
    method(vm, host, math_value, "max", bootstrap_placeholder);
    method(vm, host, math_value, "imul", bootstrap_placeholder);
    method(vm, host, math_value, "clz32", bootstrap_placeholder);
    let math_atom = vm.atoms.intern("Math");
    vm.declare_global(math_atom, math_value, true);

    ctor(vm, host, "Error", bootstrap_placeholder, Some(error_proto));
    ctor(
        vm,
        host,
        "TypeError",
        bootstrap_placeholder,
        Some(type_error_proto),
    );
    ctor(
        vm,
        host,
        "RangeError",
        bootstrap_placeholder,
        Some(range_error_proto),
    );
    ctor(
        vm,
        host,
        "ReferenceError",
        bootstrap_placeholder,
        Some(reference_error_proto),
    );
    ctor(
        vm,
        host,
        "SyntaxError",
        bootstrap_placeholder,
        Some(syntax_error_proto),
    );
    ctor(
        vm,
        host,
        "EvalError",
        bootstrap_placeholder,
        Some(eval_error_proto),
    );
    ctor(
        vm,
        host,
        "URIError",
        bootstrap_placeholder,
        Some(uri_error_proto),
    );

    ctor(
        vm,
        host,
        "RegExp",
        bootstrap_placeholder,
        Some(regexp_proto),
    );
    method(vm, host, regexp_proto_value, "test", bootstrap_placeholder);

    ctor(
        vm,
        host,
        "ArrayBuffer",
        bootstrap_placeholder,
        Some(array_buffer_proto),
    );
    ctor(
        vm,
        host,
        "Uint8Array",
        bootstrap_placeholder,
        Some(uint8_array_proto),
    );
    ctor(
        vm,
        host,
        "Int32Array",
        bootstrap_placeholder,
        Some(int32_array_proto),
    );
    ctor(
        vm,
        host,
        "Uint32Array",
        bootstrap_placeholder,
        Some(uint32_array_proto),
    );
    ctor(
        vm,
        host,
        "Float64Array",
        bootstrap_placeholder,
        Some(float64_array_proto),
    );
    ctor(
        vm,
        host,
        "DataView",
        bootstrap_placeholder,
        Some(data_view_proto),
    );

    global_fn(vm, "isNaN", super::is_nan);
    global_fn(vm, "isFinite", super::is_finite);
    global_fn(vm, "parseInt", bootstrap_placeholder);
    global_fn(vm, "parseFloat", bootstrap_placeholder);
    global_fn(vm, "eval", super::install::global_eval);

    vm.exit_roots(base);
    Ok(intrinsics)
}
