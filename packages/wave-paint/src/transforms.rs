// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transform origin and singularity helpers shared by Stylo and Sand style extraction.

pub(crate) fn bake_transform_origin(matrix: [f64; 6], origin_x: f32, origin_y: f32) -> [f64; 6] {
    let ox = f64::from(origin_x);
    let oy = f64::from(origin_y);
    [
        matrix[0],
        matrix[1],
        matrix[2],
        matrix[3],
        matrix[4] + ox * (1.0 - matrix[0]) - matrix[2] * oy,
        matrix[5] + oy * (1.0 - matrix[3]) - matrix[1] * ox,
    ]
}

/// Whether a transform matrix is singular or non-finite.
pub fn transform_is_singular(matrix: [f64; 6]) -> bool {
    let det = matrix[0] * matrix[3] - matrix[1] * matrix[2];
    !det.is_finite() || det == 0.0
}
