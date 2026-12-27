// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold ES2023 `TypedArray.prototype` change-by-copy methods behind one magic
//! prelude dispatcher. The external-buffer guard stays in the method wrappers.

use crate::builtins::meta::{MethodSpec, install_methods};
use crate::builtins::prelude::{CaptureMode, PreludeExtra, PreludeSpec};
use crate::builtins::{R, arg};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

const CAPTURED: &str = "\0ks_ta_cold_captured";
const IMPLEMENTATION: &str = "\0ks_ta_cold_impl";

const NO_INTRINSICS: [&[&str]; 0] = [];

#[rustfmt::skip]
fn ta_cold_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let magic = arg(args, 0).as_i32().unwrap_or(0);
    let receiver = arg(args, 1);
    let first = arg(args, 2);
    let second = arg(args, 3);
    match magic {
        0 => super::view::ta_reversed(vm, host, receiver, &[]),
        1 => super::methods::ta_to_sorted(vm, host, receiver, &[first]),
        _ => super::methods::ta_with(vm, host, receiver, &[first, second]),
    }
}

#[rustfmt::skip]
const NATIVES: [PreludeExtra; 1] = [PreludeExtra::Native("taCold", ta_cold_native)];

#[rustfmt::skip]
const PRELUDE: &str = concat!(
    "(function(taCold){\"use strict\";",
    "return function(magic,a,b){return taCold(magic,this,a,b);};})",
);

#[rustfmt::skip]
const TA_COLD_SPEC: PreludeSpec = PreludeSpec {
    source: PRELUDE,
    capture: CaptureMode::Paths { intrinsics: &NO_INTRINSICS, extras: &NATIVES },
    captured: CAPTURED,
    prefix: &[],
    outputs: &[],
    result_name: IMPLEMENTATION,
    result_hidden: true,
};

pub(super) const MAGIC_REVERSED: u16 = 0;
pub(super) const MAGIC_TO_SORTED: u16 = 1;
pub(super) const MAGIC_WITH: u16 = 2;

#[rustfmt::skip]
pub(super) fn invoke(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], magic: u16) -> R<Value> {
    TA_COLD_SPEC.invoke_magic(vm, host, this, args, magic)
}

#[rustfmt::skip]
fn guarded(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], name: &str, magic: u16) -> R<Value> {
    if let Some(result) = super::view::external_typed_call(vm, host, this, name, args) {
        return result;
    }
    invoke(vm, host, this, args, magic)
}

fn ta_cold_dispatch(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    let name = match magic {
        MAGIC_REVERSED => "toReversed",
        MAGIC_TO_SORTED => "toSorted",
        _ => "with",
    };
    guarded(vm, host, this, args, name, magic)
}

pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: Value) {
    TA_COLD_SPEC
        .capture(vm, host)
        .expect("TypedArray cold intrinsics");
    let methods: &[MethodSpec] = &[
        MethodSpec::magic_named("toReversed", ta_cold_dispatch, MAGIC_REVERSED, 0),
        MethodSpec::magic_named("toSorted", ta_cold_dispatch, MAGIC_TO_SORTED, 1),
        MethodSpec::magic_named("with", ta_cold_dispatch, MAGIC_WITH, 2),
    ];
    install_methods(vm, host, proto, methods);
}
