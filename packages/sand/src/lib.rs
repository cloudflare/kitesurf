// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-threaded, arena-backed, Wasm-first CSS engine with zero host coupling.

#![forbid(unsafe_code)]

pub mod animation_set;
pub(crate) mod ascii;
pub mod at_rules;
pub mod atom;
pub mod cascade;
pub mod computed;
pub mod conditional;
pub mod cssom;
pub mod dom;
#[cfg(test)]
mod fuzz;
#[cfg(test)]
mod growth_tests;
pub mod hash;
pub mod hints;
pub mod inline_vec;
pub mod limits;
pub mod properties;
pub mod selectors;
pub mod syntax;
#[cfg(test)]
mod test_support;
pub mod ua_defaults;
pub mod values;

pub use atom::{AtomId, AtomTable};
pub use computed::{ComputedBox, PaintStyle, RareLayout, StyleId, StylePool};
pub use dom::{DomView, ElementState, FontMetrics, MediaEnv, NamespaceId, NodeId};
pub use limits::{SandConfig, StyleLimits};
