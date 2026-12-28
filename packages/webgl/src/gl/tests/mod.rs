// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for the WebGL context, split by feature area.

use super::prelude::*;

mod basics;
mod compressed_texture_tests;
mod conformance_wave;
mod conformance_wave2;
mod drawing;
mod framebuffer_tests;
mod renderer_conformance;
mod security;
mod state_tests;
mod texture_tests;
mod transform_feedback;
mod wave8;
mod zero_copy_tests;

use self::basics::*;
use self::drawing::*;
use self::framebuffer_tests::*;
use self::texture_tests::*;
