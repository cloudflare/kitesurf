// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic `import(specifier, options)` import attribute extraction.

use alloc::string::String;

use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::ops::to_string_value_with_host;
use crate::vm::{Vm, get_property, own_enumerable_keys};

type Res<T> = Result<T, JsError>;
type Host<'a> = &'a mut dyn HostHooks<Vm>;

pub(crate) fn import_request(
    vm: &mut Vm,
    host: Host<'_>,
    specifier: Value,
    options: Value,
) -> Res<(String, Option<String>)> {
    let base = vm.enter_roots();
    vm.root_temp(specifier);
    vm.root_temp(options);
    let result = (|| -> Res<(String, Option<String>)> {
        let spec = to_string_value_with_host(vm, host, specifier)?;
        let id = spec
            .as_string()
            .ok_or_else(|| JsError::new(ErrorKind::TypeError, "bad spec"))?;
        let text = vm.heap.strings.to_rust_string_lossy(id);
        Ok((text, module_options_type(vm, host, options)?))
    })();
    vm.exit_roots(base);
    result
}

fn module_options_type(vm: &mut Vm, host: Host<'_>, options: Value) -> Res<Option<String>> {
    if options.is_undefined() {
        return Ok(None);
    }
    if !options.is_object() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "import options must be an object",
        ));
    }
    let with_atom = vm.atoms.intern("with");
    let with = get_property(vm, host, options, with_atom)?;
    if with.is_undefined() {
        return Ok(None);
    }
    if !with.is_object() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "import attributes must be an object",
        ));
    }
    let keys = own_enumerable_keys(vm, host, with)?;
    let base = vm.enter_roots();
    vm.root_temp(with);
    // A getter on the attributes can collect, so root the keys before reading them.
    for &key in &keys {
        vm.root_temp(key);
    }
    let outcome = (|| -> Res<Option<String>> {
        let mut mod_type = None;
        for &key in &keys {
            let Some(key_id) = key.as_string() else {
                continue;
            };
            let key_text = vm.heap.strings.to_rust_string_lossy(key_id);
            let atom = vm.atoms.intern(&key_text);
            let value = get_property(vm, host, with, atom)?;
            let Some(value_id) = value.as_string() else {
                return Err(JsError::new(
                    ErrorKind::TypeError,
                    "import attribute value must be a string",
                ));
            };
            let value_text = vm.heap.strings.to_rust_string_lossy(value_id);
            if key_text == "type" {
                mod_type = Some(value_text);
            }
        }
        Ok(mod_type)
    })();
    vm.exit_roots(base);
    outcome
}
