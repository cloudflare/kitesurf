// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS filter color-matrix helpers shared by Stylo and Sand style extraction.

fn identity_matrix() -> [f32; 20] {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ]
}

pub(crate) fn brightness_matrix(factor: f32) -> [f32; 20] {
    [
        factor, 0.0, 0.0, 0.0, 0.0, //
        0.0, factor, 0.0, 0.0, 0.0, //
        0.0, 0.0, factor, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ]
}

pub(crate) fn contrast_matrix(factor: f32) -> [f32; 20] {
    let offset = 0.5 * (1.0 - factor);
    [
        factor, 0.0, 0.0, 0.0, offset, //
        0.0, factor, 0.0, 0.0, offset, //
        0.0, 0.0, factor, 0.0, offset, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ]
}

pub(crate) fn invert_matrix(amount: f32) -> [f32; 20] {
    let scale = 1.0 - 2.0 * amount;
    [
        scale, 0.0, 0.0, 0.0, amount, //
        0.0, scale, 0.0, 0.0, amount, //
        0.0, 0.0, scale, 0.0, amount, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ]
}

pub(crate) fn alpha_matrix(amount: f32) -> [f32; 20] {
    let mut m = identity_matrix();
    m[18] = amount;
    m
}

pub(crate) fn grayscale_matrix(amount: f32) -> [f32; 20] {
    let m = [
        0.2126, 0.7152, 0.0722, 0.0, 0.0, //
        0.2126, 0.7152, 0.0722, 0.0, 0.0, //
        0.2126, 0.7152, 0.0722, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ];
    lerp_matrix(amount, m)
}

pub(crate) fn sepia_matrix(amount: f32) -> [f32; 20] {
    let m = [
        0.393, 0.769, 0.189, 0.0, 0.0, //
        0.349, 0.686, 0.168, 0.0, 0.0, //
        0.272, 0.534, 0.131, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ];
    lerp_matrix(amount, m)
}

pub(crate) fn saturate_matrix(amount: f32) -> [f32; 20] {
    [
        0.213 + 0.787 * amount,
        0.715 - 0.715 * amount,
        0.072 - 0.072 * amount,
        0.0,
        0.0, //
        0.213 - 0.213 * amount,
        0.715 + 0.285 * amount,
        0.072 - 0.072 * amount,
        0.0,
        0.0, //
        0.213 - 0.213 * amount,
        0.715 - 0.715 * amount,
        0.072 + 0.928 * amount,
        0.0,
        0.0, //
        0.0,
        0.0,
        0.0,
        1.0,
        0.0, //
    ]
}

pub(crate) fn hue_rotate_matrix(radians: f32) -> [f32; 20] {
    let (sin, cos) = radians.sin_cos();
    [
        0.213 + cos * 0.787 - sin * 0.213,
        0.715 - cos * 0.715 - sin * 0.715,
        0.072 - cos * 0.072 + sin * 0.928,
        0.0,
        0.0,
        0.213 - cos * 0.213 + sin * 0.143,
        0.715 + cos * 0.285 + sin * 0.140,
        0.072 - cos * 0.072 - sin * 0.283,
        0.0,
        0.0,
        0.213 - cos * 0.213 - sin * 0.787,
        0.715 - cos * 0.715 + sin * 0.715,
        0.072 + cos * 0.928 + sin * 0.072,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
    ]
}

fn lerp_matrix(amount: f32, target: [f32; 20]) -> [f32; 20] {
    let identity = identity_matrix();
    let amount = amount.clamp(0.0, 1.0);
    std::array::from_fn(|i| identity[i] + (target[i] - identity[i]) * amount)
}
