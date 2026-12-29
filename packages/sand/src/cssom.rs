// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM support: keyframes and registered properties.

pub mod animation;
pub mod property_reg;

pub use animation::{parse_keyframes, KeyframeStop, KeyframesRule};
pub use property_reg::{PropertyRegistration, PropertyRegistry, PropertySyntax, SyntaxType};
