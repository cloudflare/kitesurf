// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module graph, two-phase loader, and namespace objects.

pub mod graph;
pub(crate) mod host_namespace;
pub mod namespace;
pub mod options;
pub mod rewrite;
pub mod runtime;
pub mod tla;

#[cfg(test)]
mod evaluation_tests;
#[cfg(test)]
mod nesting_tests;
#[cfg(test)]
mod runtime_tests;
