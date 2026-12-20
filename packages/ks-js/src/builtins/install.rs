// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Central installer invoking all extended ECMA-262 builtin modules.

use crate::error::JsError;
use crate::host::HostHooks;
use crate::realm::{Intrinsics, Realm};
use crate::vm::Vm;

/// Installs the bootstrap and extended builtins and returns realm intrinsics.
pub fn install_bootstrap_realm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Intrinsics, JsError> {
    let intrinsics = super::bootstrap::install(vm, host)?;
    install_all(vm, host, intrinsics);
    Ok(intrinsics)
}

/// Installs all extended builtin namespaces on top of the bootstrap realm.
pub fn install_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, intrinsics: Intrinsics) {
    let mut realm = Realm {
        vm: Vm::new(),
        intrinsics,
    };
    super::number::install_number_builtins(vm, &mut realm);
    super::math::install_math_builtins(vm, &mut realm);
    super::bigint::install_bigint_builtins(vm, &mut realm);
    super::date::install_date_builtins(vm, &mut realm);
    super::json::install_json_builtins(vm, &mut realm);
    super::promise::install_promise_builtins(vm, &mut realm);
    super::generator::install_iterator_builtins(vm, &mut realm);
    super::collections::install_collections_builtins(vm, &mut realm);
    super::proxy::install_proxy_builtins(vm, host);
    super::reflect::install_reflect_builtins(vm, host);
}
