// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! GL format and pixel-type enum values shared with modules below the `gl` layer.
//! `crate::gl::constants` re-exports these, so `gl` callers stay unchanged.

// Pixel formats.
pub const RGBA: u32 = 0x1908;

// Pixel types.
pub const FLOAT: u32 = 0x1406;
pub const HALF_FLOAT: u32 = 0x140B;
pub const HALF_FLOAT_OES: u32 = 0x8D61;

// Sized float internal formats.
pub const R32F: u32 = 0x822E;
pub const RG32F: u32 = 0x8230;
pub const RGB32F: u32 = 0x8815;
pub const RGBA32F: u32 = 0x8814;
