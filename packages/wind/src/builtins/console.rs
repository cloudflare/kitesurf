// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal `console` methods and the `print` global for standalone evaluation.

use alloc::string::String;

use super::object::{define_data, set_function_meta};
use super::{R, fresh_object, global_fn, sval, to_text};
use crate::atom::Atom;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;

const CONSOLE_METHODS: &[(&str, u32)] = &[
    ("assert", 0),
    ("clear", 0),
    ("context", 1),
    ("count", 0),
    ("countReset", 0),
    ("debug", 0),
    ("dir", 0),
    ("dirxml", 0),
    ("error", 0),
    ("group", 0),
    ("groupCollapsed", 0),
    ("groupEnd", 0),
    ("info", 0),
    ("log", 0),
    ("profile", 0),
    ("profileEnd", 0),
    ("table", 0),
    ("time", 0),
    ("timeEnd", 0),
    ("timeLog", 0),
    ("timeStamp", 0),
    ("trace", 0),
    ("warn", 0),
];

fn format_args(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> R<String> {
    let mut out = String::new();
    for (index, &value) in args.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let text = to_text(vm, host, value)?;
        out.push_str(&text);
    }
    Ok(out)
}

fn emit_line(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> R<Value> {
    let line = format_args(vm, host, args)?;
    host.console_write(&line);
    Ok(Value::UNDEFINED)
}

fn console_log(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    emit_line(vm, host, args)
}

fn print(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    emit_line(vm, host, args)
}

#[optimize(size)]
fn define_console_method(vm: &mut Vm, console: crate::value::ObjectId, name: &str, length: u32) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, console_log);
    set_function_meta(vm, native, name, length);
    let flags = PropertyFlags(
        PropertyFlags::WRITABLE.0 | PropertyFlags::ENUMERABLE.0 | PropertyFlags::CONFIGURABLE.0,
    );
    let _ = define_data(vm, console, atom, native, flags);
}

/// Installs the `console` namespace and the `print` global.
#[optimize(size)]
#[inline(never)]
pub fn install_console_builtins(vm: &mut Vm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    let console_proto = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class0,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    vm.root_temp(Value::from_object(console_proto));
    let console = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        Some(console_proto),
    );
    let value = Value::from_object(console);
    vm.root_temp(value);
    for &(name, length) in CONSOLE_METHODS {
        define_console_method(vm, console, name, length);
    }
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, "console");
    vm.root_temp(tag);
    let _ = define_data(vm, console, tag_atom, tag, PropertyFlags::CONFIGURABLE);
    let _ = &mut host;
    let atom = vm.atoms.intern("console");
    vm.declare_global(atom, value, true);
    global_fn(vm, "print", print);
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::borrow::ToOwned;
    use alloc::string::String;
    use alloc::vec::Vec;

    #[test]
    fn console_keeps_its_own_empty_prototype() {
        let source = "const proto = Object.getPrototypeOf(console); \
            [Object.getPrototypeOf(proto) === Object.prototype, Reflect.ownKeys(proto).length, \
            Object.prototype.toString.call(proto)].join()";
        assert_eq!(
            crate::eval_fresh(source).expect("console"),
            "true,0,[object Object]"
        );
    }

    #[test]
    fn console_and_print_forward_lines_to_host_hook() {
        struct CaptureHost(Vec<String>);
        impl crate::host::HostHooks<crate::vm::Vm> for CaptureHost {
            fn queues_microtasks(&self) -> bool {
                false
            }
            fn console_write(&mut self, line: &str) {
                self.0.push(line.to_owned());
            }
        }
        let mut realm = crate::Realm::new().expect("realm");
        let mut host = CaptureHost(Vec::new());
        realm
            .eval_value("console.log('a', 1); print('b', 2);", &mut host)
            .expect("eval");
        assert_eq!(host.0, vec!["a 1".to_owned(), "b 2".to_owned()]);
    }
}
