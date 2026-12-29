// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! External host namespace modules: export discovery and live binding registration.

use alloc::string::String;

use crate::atom::Atom;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::module::graph::{ModuleId, ModuleStaticInfo};
use crate::module::namespace::{mangle_atom, ns_atom};
use crate::value::Value;
use crate::vm::{Vm, own_enumerable_keys};

type Res<T> = Result<T, JsError>;

pub(crate) fn prepare_namespace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Res<ModuleStaticInfo> {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let keys = match own_enumerable_keys(vm, host, value) {
        Ok(keys) => keys,
        Err(error) => {
            vm.exit_roots(base);
            return Err(error);
        }
    };
    let mut info = ModuleStaticInfo::default();
    for &key in &keys {
        vm.root_temp(key);
    }
    for key in keys {
        let Some(id) = key.as_string() else { continue };
        let name = vm.heap.strings.to_rust_string_lossy(id);
        let atom = vm.atoms.intern(&name);
        info.local_exports.push((name, atom));
    }
    vm.heap.keep_alive_until_job_end(value);
    vm.exit_roots(base);
    Ok(info)
}

pub(crate) fn register_live_exports(
    vm: &mut Vm,
    seed: u32,
    id: ModuleId,
    exports: &[(String, Atom)],
) {
    let ns_global = ns_atom(vm, seed, id);
    for (_, atom) in exports {
        let global = mangle_atom(vm, seed, id, *atom);
        vm.live_globals.insert(global, (ns_global, *atom));
        vm.shadow_global(global);
    }
}
