// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind evaluation of page expressions and its bridge to the V8 page isolate.

#[allow(
    dead_code,
    unused_mut,
    clippy::bool_comparison,
    clippy::declare_interior_mutable_const,
    clippy::duplicated_attributes,
    clippy::needless_borrows_for_generic_args,
    clippy::too_many_arguments
)]
pub(crate) mod lease_table;
pub(crate) mod wind_bridge;
#[cfg(target_arch = "wasm32")]
pub(crate) mod wind_bridge_exports;
pub(crate) mod wind_cc;
pub(crate) mod wind_dom_fastpath;
pub(crate) mod wind_eval;
#[cfg(target_arch = "wasm32")]
pub(crate) mod wind_eval_exports;
pub(crate) mod wind_runtime;
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) mod reentry_stats;
#[cfg(target_arch = "wasm32")]
pub(crate) mod wind_v8_host;
pub(crate) mod wind_wasm_exports;
// Only the wasm-only V8 bridge and the wasm clock read it.
#[cfg(target_arch = "wasm32")]
pub(crate) mod internals;
pub(crate) mod import_scripts;

#[cfg(test)]
mod tests;
