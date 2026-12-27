// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Declarative loader for JavaScript builtin preludes that compile on first use.

use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm, get_element, get_property};

use super::install::evaluate_late_builtin;
use super::{R, array_get, array_len, err, make_array_owned, with_roots};

/// How a prelude gathers the arguments it keeps across late compilation.
#[derive(Clone, Copy)]
pub(crate) enum CaptureMode {
    Paths {
        intrinsics: &'static [&'static [&'static str]],
        extras: &'static [PreludeExtra],
    },
    Existing(&'static str),
}

/// An argument captured after the global intrinsic paths.
#[derive(Clone, Copy)]
pub(crate) enum PreludeExtra {
    Native(&'static str, NativeFnPtr),
    Global(&'static str),
}

/// Where one part of a prelude result is stored.
#[derive(Clone, Copy)]
pub(crate) enum PreludeOutput {
    Index {
        index: u32,
        name: &'static str,
        hidden: bool,
    },
    Property {
        key: &'static str,
        name: &'static str,
        hidden: bool,
        proposals_only: bool,
    },
}

/// A JavaScript prelude, its captured arguments, and where its results go.
#[derive(Clone, Copy)]
pub(crate) struct PreludeSpec {
    pub source: &'static str,
    pub capture: CaptureMode,
    pub captured: &'static str,
    pub prefix: &'static [&'static str],
    pub outputs: &'static [PreludeOutput],
    pub result_name: &'static str,
    pub result_hidden: bool,
}

impl PreludeSpec {
    /// Captures the prelude arguments while the realm is still being installed.
    #[optimize(size)]
    pub(crate) fn capture(&self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
        with_roots(vm, |vm| {
            let value = match self.capture {
                CaptureMode::Paths { intrinsics, extras } => {
                    capture_paths(vm, host, intrinsics, extras)?
                }
                CaptureMode::Existing(name) => {
                    let value = global_value(vm, name);
                    vm.root_temp(value);
                    value
                }
            };
            vm.root_temp(value);
            let atom = vm.atoms.intern(self.captured);
            vm.declare_hidden(atom, value);
            Ok(())
        })
    }

    /// Compiles the prelude once and installs its outputs.
    #[optimize(size)]
    pub(crate) fn ensure(&self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<Value> {
        with_roots(vm, |vm| {
            if let Some(value) = cached(vm, self.result_name) {
                vm.root_temp(value);
                return Ok(value);
            }
            let args = self.arguments(vm)?;
            let factory = evaluate_late_builtin(vm, host, self.source)?;
            vm.root_temp(factory);
            let result = vm.call_value(factory, Value::UNDEFINED, &args, host)?;
            vm.root_temp(result);
            self.store_outputs(vm, host, result)?;
            if !self.result_name.is_empty() {
                store_output(vm, self.result_name, result, self.result_hidden);
            }
            Ok(result)
        })
    }

    /// Compiles the prelude once and calls its result with `this` and `args`.
    #[optimize(size)]
    pub(crate) fn invoke(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        args: &[Value],
    ) -> R<Value> {
        with_roots(vm, |vm| {
            vm.root_temp(this);
            for &arg in args {
                vm.root_temp(arg);
            }
            let implementation = self.ensure(vm, host)?;
            vm.root_temp(implementation);
            vm.call_value(implementation, this, args, host)
        })
    }

    /// Compiles the prelude once and calls its result with `magic` prepended to `args`.
    #[optimize(size)]
    pub(crate) fn invoke_magic(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        args: &[Value],
        magic: u16,
    ) -> R<Value> {
        with_roots(vm, |vm| {
            vm.root_temp(this);
            for &arg in args {
                vm.root_temp(arg);
            }
            let implementation = self.ensure(vm, host)?;
            vm.root_temp(implementation);
            let mut call_args = Vec::with_capacity(args.len() + 1);
            call_args.push(Value::from_i32(i32::from(magic)));
            call_args.extend_from_slice(args);
            vm.call_value(implementation, this, &call_args, host)
        })
    }

    #[optimize(size)]
    fn arguments(&self, vm: &mut Vm) -> R<Vec<Value>> {
        let mut args = Vec::new();
        for &name in self.prefix {
            let value = global_value(vm, name);
            vm.root_temp(value);
            args.push(value);
        }
        let atom = vm.atoms.intern(self.captured);
        let captured = vm
            .global_binding(atom)
            .map_or(Value::UNDEFINED, |binding| binding.value);
        vm.root_temp(captured);
        match self.capture {
            CaptureMode::Paths { .. } => push_captured(vm, captured, &mut args)?,
            CaptureMode::Existing(_) => args.push(captured),
        }
        Ok(args)
    }

    #[optimize(size)]
    fn store_outputs(&self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>, result: Value) -> R<()> {
        for output in self.outputs {
            match *output {
                PreludeOutput::Index {
                    index,
                    name,
                    hidden,
                } => {
                    let value = get_element(vm, host, result, Value::from_i32(index as i32))?;
                    vm.root_temp(value);
                    store_output(vm, name, value, hidden);
                }
                PreludeOutput::Property {
                    key,
                    name,
                    hidden,
                    proposals_only,
                } => {
                    if proposals_only && !vm.proposals {
                        continue;
                    }
                    let atom = vm.atoms.intern(key);
                    let value = get_property(vm, host, result, atom)?;
                    vm.root_temp(value);
                    store_output(vm, name, value, hidden);
                }
            }
        }
        Ok(())
    }
}

#[optimize(size)]
fn capture_paths(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    intrinsics: &[&[&str]],
    extras: &[PreludeExtra],
) -> R<Value> {
    let mut values = Vec::with_capacity(intrinsics.len() + extras.len());
    for path in intrinsics {
        let value = resolve_path(vm, host, path)?;
        vm.root_temp(value);
        values.push(value);
    }
    for extra in extras {
        let value = match *extra {
            PreludeExtra::Native(name, func) => {
                let atom = vm.atoms.intern(name);
                vm.register_native(atom, func)
            }
            PreludeExtra::Global(name) => global_value(vm, name),
        };
        vm.root_temp(value);
        values.push(value);
    }
    make_array_owned(vm, values)
}

#[optimize(size)]
fn push_captured(vm: &mut Vm, captured: Value, args: &mut Vec<Value>) -> R<()> {
    let Some(id) = captured.as_object() else {
        return Err(err(
            ErrorKind::InternalError,
            "prelude capture is not an array",
        ));
    };
    for index in 0..array_len(vm, id) {
        let value = array_get(vm, id, index);
        vm.root_temp(value);
        args.push(value);
    }
    Ok(())
}

#[optimize(size)]
fn resolve_path(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, path: &[&str]) -> R<Value> {
    let Some((first, rest)) = path.split_first() else {
        return Err(err(ErrorKind::InternalError, "empty prelude capture path"));
    };
    let mut value = global_value(vm, first);
    vm.root_temp(value);
    for name in rest {
        let atom = vm.atoms.intern(name);
        value = get_property(vm, host, value, atom)?;
        vm.root_temp(value);
    }
    debug_assert!(!value.is_undefined(), "{path:?} is not installed yet");
    Ok(value)
}

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom)
        .map_or(Value::UNDEFINED, |binding| binding.value)
}

#[optimize(size)]
fn cached(vm: &mut Vm, name: &str) -> Option<Value> {
    if name.is_empty() {
        return None;
    }
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).map(|binding| binding.value)
}

#[optimize(size)]
fn store_output(vm: &mut Vm, name: &str, value: Value, hidden: bool) {
    let atom = vm.atoms.intern(name);
    if hidden {
        vm.declare_hidden(atom, value);
    } else {
        vm.declare_global(atom, value, true);
    }
}
