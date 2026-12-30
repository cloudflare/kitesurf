// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand versions of the core functions that read Stylo. The switch comes later in one commit.
#![allow(dead_code)]

pub mod animation_events;
pub mod animations;
pub mod computed;
pub mod declarations;
pub mod fonts;
pub mod host_geometry;
pub mod host_paint;
pub mod print;
pub mod restyled;
pub mod rules;
pub mod svg;
pub mod waapi;
