// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal `console.log` and `print` globals for standalone evaluation.

use super::{R, fresh_object, global_fn, method, to_text};
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;

fn format_args(vm: &mut Vm, args: &[Value]) -> R<String> {
    let mut out = String::new();
    for (index, &value) in args.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let text = to_text(vm, value)?;
        out.push_str(&text);
    }
    Ok(out)
}

fn emit_line(vm: &mut Vm, args: &[Value]) -> R<Value> {
    let line = format_args(vm, args)?;
    println!("{line}");
    Ok(Value::UNDEFINED)
}

fn console_log(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    emit_line(vm, args)
}

fn print(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    emit_line(vm, args)
}

/// Installs `console.log` and the `print` global.
pub fn install_console_builtins(vm: &mut Vm, _realm: &mut Realm) {
    let mut host = crate::DefaultHost;
    let console = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    let value = Value::from_object(console);
    vm.root_temp(value);
    method(vm, &mut host, value, "log", console_log);
    let atom = vm.atoms.intern("console");
    vm.declare_global(atom, value, true);
    global_fn(vm, "print", print);
}
