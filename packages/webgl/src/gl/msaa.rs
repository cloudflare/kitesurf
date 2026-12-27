// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Subpixel sample positions, coverage masks, and alpha-to-coverage thresholds.

use super::types::MAX_SAMPLES;

/// Largest default framebuffer area that gets 4x multisampling.
pub(super) const DEFAULT_MSAA_MAX_PIXELS: usize = 128 * 128;

/// Subpixel sample offsets `(dx, dy)` in screen pixels (top-down) per sample count.
pub(super) fn sample_offsets(samples: u32) -> &'static [[f32; 2]] {
    match samples {
        0 | 1 => &[[0.0, 0.0]],
        2 => &[[-0.25, -0.25], [0.25, 0.25]],
        3 => &[[-0.25, -0.25], [0.375, -0.125], [-0.125, 0.375]],
        _ => &[
            [-0.125, -0.375],
            [0.375, -0.125],
            [-0.375, 0.125],
            [0.125, 0.375],
        ],
    }
}

/// Sample coverage bitmask for `SAMPLE_COVERAGE` value and invert flag.
pub(super) fn sample_coverage_mask(samples: u32, enabled: bool, value: f32, invert: bool) -> u8 {
    let n = samples.clamp(1, MAX_SAMPLES);
    let full = (1u8 << n) - 1;
    if !enabled || samples == 0 {
        return full;
    }
    let k = (value.clamp(0.0, 1.0) * n as f32 + 0.5).floor() as u32;
    let raw = if k == 0 { 0u8 } else { (1u8 << k.min(n)) - 1 };
    if invert {
        !raw & full
    } else {
        raw
    }
}

/// Alpha-to-coverage threshold for sample `sample_index` of `samples`.
pub(super) fn alpha_to_coverage_threshold(samples: u32, sample_index: usize) -> f32 {
    (sample_index as f32 + 0.5) / (samples.max(1) as f32)
}
