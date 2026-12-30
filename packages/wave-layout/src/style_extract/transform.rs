// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transform operations, matrix math and deferred transforms.
use std::cell::Cell;

use super::length::LengthPct;
use super::rare::RareBoxStyle;

/// One Wave-owned transform operation, with whether it uses the 3D space.
#[derive(Clone, Debug, PartialEq)]
pub struct TransformOp {
    pub(crate) kind: TransformOpKind,
    pub(crate) is_3d: bool,
}

/// The function of one deferred transform operation.
#[derive(Clone, Debug, PartialEq)]
pub enum TransformOpKind {
    Matrix([f32; 6]),
    Matrix3D([f32; 16]),
    Translate(LengthPct, LengthPct, f32),
    Scale(f32, f32, f32),
    Rotate(f32, f32, f32, f32),
    Skew(f32, f32),
    Perspective(f32),
}

/// Deferred transform operations and origin, sampled once for hashing.
#[derive(Clone, Debug, PartialEq)]
pub struct DeferredTransform {
    pub(super) ops: Box<[TransformOp]>,
    pub(super) sample: [f32; 16],
    pub(super) origin_pct: [f32; 2],
    pub(super) origin_px: [f32; 2],
}

/// Resolved state for a transform deferred until the used box size is known.
#[derive(Clone, Debug)]
pub(super) struct TransformState {
    pub(super) deferred: DeferredTransform,
    pub(super) resolved: Cell<Option<[f32; 6]>>,
    pub(super) resolved_perspective: Cell<Option<[f32; 16]>>,
    pub(super) origin_pct: Cell<[f32; 2]>,
}

/// Owned deferred transform state; equality ignores the resolved cache like the old map.
#[derive(Clone, Debug)]
pub struct DeferredSlot(pub(super) Option<Box<TransformState>>);

impl DeferredSlot {
    pub(super) fn deferred(&self) -> Option<&DeferredTransform> {
        self.0.as_deref().map(|state| &state.deferred)
    }
}

impl PartialEq for DeferredSlot {
    fn eq(&self, other: &Self) -> bool {
        self.deferred() == other.deferred()
    }
}

/// Compose a transform list and origin, deferring it when the used size is needed.
pub(super) fn split_transform(
    ops: Box<[TransformOp]>,
    origin_pct: [f32; 2],
    origin_px: [f32; 2],
) -> Option<(Option<[f32; 6]>, Option<Box<TransformState>>)> {
    let static_matrix = compose_transform_mat4(&ops, (None, None))
        .filter(|(matrix, is_3d)| !*is_3d && matrix[3] == 0.0 && matrix[7] == 0.0);
    if let Some((matrix, _)) = static_matrix {
        let transform =
            project_mat4(&matrix).map(|projected| conjugate_origin_px(projected, origin_px));
        return Some((transform, None));
    }
    let (matrix, _) = compose_transform_mat4(&ops, (Some(100.0), Some(50.0)))?;
    let state = TransformState {
        deferred: DeferredTransform {
            ops,
            sample: matrix,
            origin_pct,
            origin_px,
        },
        resolved: Cell::new(None),
        resolved_perspective: Cell::new(None),
        origin_pct: Cell::new(origin_pct),
    };
    Some((None, Some(Box::new(state))))
}

/// Set the transform of a rare style from Wave-owned operations and origin.
pub(crate) fn apply_transform(
    rare: &mut RareBoxStyle,
    ops: Option<Box<[TransformOp]>>,
    origin_pct: [f32; 2],
    origin_px: [f32; 2],
) {
    let (transform, deferred) = ops
        .and_then(|ops| split_transform(ops, origin_pct, origin_px))
        .unwrap_or((None, None));
    rare.transform = transform;
    rare.deferred_transform = DeferredSlot(deferred);
}

#[inline(never)]
pub(super) fn conjugate_origin_px(matrix: [f32; 6], px: [f32; 2]) -> [f32; 6] {
    if px == [0.0, 0.0] {
        return matrix;
    }
    mul_matrix(
        [1.0, 0.0, 0.0, 1.0, px[0], px[1]],
        mul_matrix(matrix, [1.0, 0.0, 0.0, 1.0, -px[0], -px[1]]),
    )
}

pub(super) fn mul_matrix(lhs: [f32; 6], rhs: [f32; 6]) -> [f32; 6] {
    let [a1, b1, c1, d1, e1, f1] = lhs;
    let [a2, b2, c2, d2, e2, f2] = rhs;
    [
        a1 * a2 + c1 * b2,
        b1 * a2 + d1 * b2,
        a1 * c2 + c1 * d2,
        b1 * c2 + d1 * d2,
        a1 * e2 + c1 * f2 + e1,
        b1 * e2 + d1 * f2 + f1,
    ]
}

pub type Mat4 = [f32; 16];
const IDENTITY4: Mat4 = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

pub(crate) fn mul_mat4(lhs: &Mat4, rhs: &Mat4) -> Mat4 {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0f32;
            for k in 0..4 {
                sum += lhs[k * 4 + row] * rhs[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

#[inline(never)]
pub(super) fn project_mat4(matrix: &Mat4) -> Option<[f32; 6]> {
    if matrix[3] != 0.0 || matrix[7] != 0.0 {
        return None;
    }
    let w = matrix[15];
    if !w.is_finite() || w == 0.0 {
        return None;
    }
    let inv = 1.0 / w;
    let affine = [
        matrix[0] * inv,
        matrix[1] * inv,
        matrix[4] * inv,
        matrix[5] * inv,
        matrix[12] * inv,
        matrix[13] * inv,
    ];
    affine
        .iter()
        .all(|value| value.is_finite())
        .then_some(affine)
}

pub(crate) fn translate_mat4(x: f32, y: f32, z: f32) -> Mat4 {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, x, y, z, 1.0,
    ]
}

#[inline(never)]
pub(super) fn conjugate_mat4_origin(matrix: &Mat4, ox: f32, oy: f32) -> Mat4 {
    mul_mat4(
        &translate_mat4(ox, oy, 0.0),
        &mul_mat4(matrix, &translate_mat4(-ox, -oy, 0.0)),
    )
}

fn scale_mat4(x: f32, y: f32, z: f32) -> Mat4 {
    [
        x, 0.0, 0.0, 0.0, 0.0, y, 0.0, 0.0, 0.0, 0.0, z, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

fn rotation_mat4(x: f32, y: f32, z: f32, radians: f32) -> Mat4 {
    let length = (x * x + y * y + z * z).sqrt();
    if length == 0.0 || !length.is_finite() {
        return IDENTITY4;
    }
    let (x, y, z) = (x / length, y / length, z / length);
    let (sin, cos) = radians.sin_cos();
    let t = 1.0 - cos;
    [
        t * x * x + cos,
        t * x * y + sin * z,
        t * x * z - sin * y,
        0.0,
        t * x * y - sin * z,
        t * y * y + cos,
        t * y * z + sin * x,
        0.0,
        t * x * z + sin * y,
        t * y * z - sin * x,
        t * z * z + cos,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ]
}

fn resolve_lp(lp: LengthPct, basis: Option<f32>) -> Option<f32> {
    match basis {
        Some(basis) => Some(lp.resolve(basis)),
        None => match lp {
            LengthPct::Px(px) => Some(px),
            LengthPct::Calc { px, pct }
            | LengthPct::MinConstPct { px, pct }
            | LengthPct::MaxConstPct { px, pct }
                if pct == 0.0 =>
            {
                Some(px)
            }
            _ => None,
        },
    }
}

fn transform_op_matrix(
    op: &TransformOpKind,
    reference: (Option<f32>, Option<f32>),
) -> Option<Mat4> {
    let (width, height) = reference;
    Some(match op {
        TransformOpKind::Matrix(m) => [
            m[0], m[1], 0.0, 0.0, m[2], m[3], 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, m[4], m[5], 0.0, 1.0,
        ],
        TransformOpKind::Matrix3D(m) => *m,
        TransformOpKind::Skew(ax, ay) => [
            1.0,
            ay.tan(),
            0.0,
            0.0,
            ax.tan(),
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ],
        TransformOpKind::Translate(x, y, z) => {
            translate_mat4(resolve_lp(*x, width)?, resolve_lp(*y, height)?, *z)
        }
        TransformOpKind::Scale(x, y, z) => scale_mat4(*x, *y, *z),
        TransformOpKind::Rotate(x, y, z, radians) => rotation_mat4(*x, *y, *z, *radians),
        TransformOpKind::Perspective(distance) => {
            if distance.is_finite() && *distance > 0.0 {
                let mut matrix = IDENTITY4;
                matrix[11] = -1.0 / distance;
                matrix
            } else {
                IDENTITY4
            }
        }
    })
}

#[inline(never)]
pub fn compose_transform_mat4(
    ops: &[TransformOp],
    reference: (Option<f32>, Option<f32>),
) -> Option<(Mat4, bool)> {
    let mut matrix = IDENTITY4;
    let mut is_3d = false;
    for op in ops {
        let next = transform_op_matrix(&op.kind, reference)?;
        matrix = mul_mat4(&matrix, &next);
        is_3d |= op.is_3d;
    }
    Some((matrix, is_3d))
}
