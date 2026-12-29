// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM support: keyframes, container queries, and registered properties.

pub mod animation;
pub mod container;
pub mod declaration_block;
pub mod easing;
pub mod interpolate;
pub mod property_reg;
pub mod rule_list;
mod shorthand_text;
pub mod specified_text;
pub mod timing;

pub use animation::{parse_keyframes, KeyframeStop, KeyframesRule};
pub use container::{eval_container_query, ContainerMetrics};
pub use declaration_block::DeclarationBlock;
pub use easing::{Easing, StepPosition};
pub use property_reg::{PropertyRegistration, PropertyRegistry, PropertySyntax, SyntaxType};
