// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Phase 1 CDP dispatch for the Drop-V8 runtime engine.
//! Uses only public engine/state/trait APIs and a tiny self-contained JSON codec.

mod accessibility;
mod css_query;
mod diagnostics;
mod dispatch;
mod dom;
pub(crate) mod frames;
mod host_bridge;
pub(crate) mod input;
pub(crate) mod json;
pub(crate) mod mutations;
pub(crate) mod paint;
pub(crate) mod pdf;
mod runtime;
#[cfg(test)]
mod tests;

pub use dispatch::dispatch_cdp;
pub(crate) use host_bridge::install_binding_functions;
