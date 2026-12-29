// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transform interpolation: function pairs, then 2D matrix decomposition.

use super::{interpolate_length, interpolate_number, split_top_level};
use crate::ascii::{eq_ci, parse_css_f32};
use crate::computed::serialize::fmt_num;
use crate::computed::shapes::parse_angle_deg;
use crate::computed::shadows_transforms::{
    compose_2d_matrix, compose_4d_matrix, identity4, multiply_4x4, parse_transform_list,
    write_transform, TransformLength, TransformOp,
};
use crate::computed::LengthPct;
use crate::limits::StyleLimits;
use crate::values::calc::{parse_length_or_pct_tree, CalcLength, EvalContext};

fn lerp(a: f64, b: f64, progress: f64) -> f64 {
    a + (b - a) * progress
}

fn lerp_angle(from: f64, to: f64, progress: f64, turn: f64) -> f64 {
    let mut delta = to - from;
    if delta > turn / 2.0 {
        delta -= turn;
    } else if delta < -turn / 2.0 {
        delta += turn;
    }
    from + delta * progress
}

fn tri(a: &str, b: &str, c: &str) -> [String; 3] {
    [a.to_owned(), b.to_owned(), c.to_owned()]
}

struct Func<'a> {
    name: &'a str,
    args: Vec<&'a str>,
    text: &'a str,
}

fn parse_list(input: &str) -> Option<Vec<Func<'_>>> {
    let s = input.trim_ascii();
    if eq_ci(s, "none") {
        return Some(Vec::new());
    }
    split_top_level(s, true)
        .into_iter()
        .map(parse_func)
        .collect()
}

fn parse_func(item: &str) -> Option<Func<'_>> {
    let open = item.find('(')?;
    let inner = item.strip_suffix(')')?.get(open + 1..)?;
    Some(Func {
        name: &item[..open],
        args: split_top_level(inner, false),
        text: item,
    })
}

enum Form {
    Translate([String; 3]),
    Scale([String; 3]),
    Rotate([f32; 3], String),
    Skew([String; 3]),
    Perspective(String),
}

fn common_form(f: &Func) -> Option<Form> {
    let lower = f.name.to_ascii_lowercase();
    let get = |i: usize| f.args.get(i).copied();
    Some(match lower.as_str() {
        "translate" => Form::Translate(tri(get(0)?, get(1).unwrap_or("0px"), "0px")),
        "translatex" => Form::Translate(tri(get(0)?, "0px", "0px")),
        "translatey" => Form::Translate(tri("0px", get(0)?, "0px")),
        "translatez" => Form::Translate(tri("0px", "0px", get(0)?)),
        "translate3d" => Form::Translate(tri(get(0)?, get(1)?, get(2)?)),
        "scale" => {
            let x = get(0)?;
            Form::Scale(tri(x, get(1).unwrap_or(x), "1"))
        }
        "scalex" => Form::Scale(tri(get(0)?, "1", "1")),
        "scaley" => Form::Scale(tri("1", get(0)?, "1")),
        "scalez" => Form::Scale(tri("1", "1", get(0)?)),
        "scale3d" => Form::Scale(tri(get(0)?, get(1)?, get(2)?)),
        "rotate" | "rotatez" => Form::Rotate([0.0, 0.0, 1.0], get(0)?.to_owned()),
        "rotatex" => Form::Rotate([1.0, 0.0, 0.0], get(0)?.to_owned()),
        "rotatey" => Form::Rotate([0.0, 1.0, 0.0], get(0)?.to_owned()),
        "rotate3d" => Form::Rotate(
            [
                parse_css_f32(get(0)?)?,
                parse_css_f32(get(1)?)?,
                parse_css_f32(get(2)?)?,
            ],
            get(3)?.to_owned(),
        ),
        "skew" => Form::Skew(tri(get(0)?, get(1).unwrap_or("0deg"), "0deg")),
        "skewx" => Form::Skew(tri(get(0)?, "0deg", "0deg")),
        "skewy" => Form::Skew(tri("0deg", get(0)?, "0deg")),
        "perspective" => Form::Perspective(get(0)?.to_owned()),
        _ => return None,
    })
}

fn identity_form(form: &Form) -> Form {
    match form {
        Form::Translate(_) => Form::Translate(tri("0px", "0px", "0px")),
        Form::Scale(_) => Form::Scale(tri("1", "1", "1")),
        Form::Rotate(axis, _) => Form::Rotate(*axis, "0deg".to_owned()),
        Form::Skew(_) => Form::Skew(tri("0deg", "0deg", "0deg")),
        Form::Perspective(_) => Form::Perspective("none".to_owned()),
    }
}

#[derive(Clone, Copy)]
enum ArgKind {
    Length,
    Number,
    Angle,
}

fn interp_angle(from: &str, to: &str, progress: f64, limits: &StyleLimits) -> Option<String> {
    let eval = EvalContext::default();
    let a = parse_angle_deg(from, &eval, limits)?;
    let b = parse_angle_deg(to, &eval, limits)?;
    let deg = lerp_angle(f64::from(a), f64::from(b), progress, 360.0) as f32;
    Some(format!("{}deg", fmt_num(deg)))
}

fn interp_args(
    a: &[String; 3],
    b: &[String; 3],
    kind: ArgKind,
    progress: f64,
    limits: &StyleLimits,
) -> Option<[String; 3]> {
    let mut out = tri("", "", "");
    for index in 0..3 {
        out[index] = match kind {
            ArgKind::Length => interpolate_length(&a[index], &b[index], progress, limits)?,
            ArgKind::Number => {
                interpolate_number("transform", &a[index], &b[index], progress, limits)?
            }
            ArgKind::Angle => interp_angle(&a[index], &b[index], progress, limits)?,
        };
    }
    Some(out)
}

fn same_axis(a: [f32; 3], b: [f32; 3]) -> bool {
    let cross = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    dot > 0.0 && cross.iter().all(|c| c.abs() <= 1e-6)
}

fn interpolate_form(a: &Form, b: &Form, progress: f64, limits: &StyleLimits) -> Option<Form> {
    let mixed = match (a, b) {
        (Form::Translate(x), Form::Translate(y)) => {
            Form::Translate(interp_args(x, y, ArgKind::Length, progress, limits)?)
        }
        (Form::Scale(x), Form::Scale(y)) => {
            Form::Scale(interp_args(x, y, ArgKind::Number, progress, limits)?)
        }
        (Form::Skew(x), Form::Skew(y)) => {
            Form::Skew(interp_args(x, y, ArgKind::Angle, progress, limits)?)
        }
        (Form::Rotate(ax, aa), Form::Rotate(bx, ba)) => {
            if !same_axis(*ax, *bx) {
                return None;
            }
            Form::Rotate(*ax, interp_angle(aa, ba, progress, limits)?)
        }
        (Form::Perspective(x), Form::Perspective(y)) => {
            Form::Perspective(interpolate_perspective(x, y, progress, limits)?)
        }
        _ => return None,
    };
    Some(mixed)
}

fn write_form(form: &Form, same_name: Option<&str>) -> String {
    let lower = same_name.map(str::to_ascii_lowercase);
    let lower = lower.as_deref();
    match form {
        Form::Translate(a) => {
            let args = match lower {
                Some("translatex") => a[0].clone(),
                Some("translatey") => a[1].clone(),
                Some("translatez") => a[2].clone(),
                Some("translate") => {
                    let mut parts = vec![a[0].clone()];
                    if a[1] != "0px" || a[2] != "0px" {
                        parts.push(a[1].clone());
                    }
                    if a[2] != "0px" {
                        parts.push(a[2].clone());
                    }
                    parts.join(", ")
                }
                _ => a.join(", "),
            };
            format!("{}({args})", same_name.unwrap_or("translate3d"))
        }
        Form::Scale(a) => {
            let args = match lower {
                Some("scalex") => a[0].clone(),
                Some("scaley") => a[1].clone(),
                Some("scalez") => a[2].clone(),
                Some("scale") if a[0] == a[1] => a[0].clone(),
                Some("scale") => format!("{}, {}", a[0], a[1]),
                _ => a.join(", "),
            };
            format!("{}({args})", same_name.unwrap_or("scale3d"))
        }
        Form::Skew(a) => {
            let args = match lower {
                Some("skewx") => a[0].clone(),
                Some("skewy") => a[1].clone(),
                Some("skew") if a[1] == "0deg" => a[0].clone(),
                _ => format!("{}, {}", a[0], a[1]),
            };
            format!("{}({args})", same_name.unwrap_or("skew"))
        }
        Form::Rotate(axis, deg) => write_rotate(axis, deg, same_name),
        Form::Perspective(d) => format!("perspective({d})"),
    }
}

fn write_rotate(axis: &[f32; 3], deg: &str, same_name: Option<&str>) -> String {
    let common = match same_name {
        Some(n) if eq_ci(n, "rotate3d") => "rotate3d",
        Some(n) => return format!("{n}({deg})"),
        None if *axis == [0.0, 0.0, 1.0] => return format!("rotate({deg})"),
        None if *axis == [1.0, 0.0, 0.0] => return format!("rotateX({deg})"),
        None if *axis == [0.0, 1.0, 0.0] => return format!("rotateY({deg})"),
        None => "rotate3d",
    };
    let name = same_name.unwrap_or(common);
    let args = format!(
        "{}, {}, {}, {deg}",
        fmt_num(axis[0]),
        fmt_num(axis[1]),
        fmt_num(axis[2])
    );
    format!("{name}({args})")
}

fn pair_text(a: &Func, b: &Func, progress: f64, limits: &StyleLimits) -> Option<String> {
    let (fa, fb) = (common_form(a)?, common_form(b)?);
    let mixed = interpolate_form(&fa, &fb, progress, limits)?;
    let same = eq_ci(a.name, b.name).then_some(a.name);
    Some(write_form(&mixed, same))
}

fn interpolate_perspective(
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    let a = perspective_reciprocal(from, limits)?;
    let b = perspective_reciprocal(to, limits)?;
    let reciprocal = a + (b - a) * progress;
    if reciprocal == 0.0 {
        return Some("none".to_owned());
    }
    let distance = (1.0 / reciprocal) as f32;
    if !distance.is_finite() {
        return None;
    }
    Some(format!("{}px", fmt_num(distance)))
}

fn perspective_reciprocal(text: &str, limits: &StyleLimits) -> Option<f64> {
    let s = text.trim_ascii();
    if eq_ci(s, "none") {
        return Some(0.0);
    }
    let eval = EvalContext::default();
    let px = match parse_length_or_pct_tree(s, &eval, limits)? {
        CalcLength::Px(px) if px != 0.0 => f64::from(px),
        _ => return None,
    };
    Some(1.0 / px)
}

fn identity_text(f: &Func, progress: f64, limits: &StyleLimits, is_from: bool) -> Option<String> {
    let form = match common_form(f) {
        Some(form) => form,
        None => return matrix_identity_text(f, progress, limits, is_from),
    };
    let ident = identity_form(&form);
    let mixed = if is_from {
        interpolate_form(&form, &ident, progress, limits)?
    } else {
        interpolate_form(&ident, &form, progress, limits)?
    };
    Some(write_form(&mixed, Some(f.name)))
}

fn matrix_identity_text(
    f: &Func,
    progress: f64,
    limits: &StyleLimits,
    is_from: bool,
) -> Option<String> {
    let identity = if eq_ci(f.name, "matrix") {
        TransformOp::Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
    } else if eq_ci(f.name, "matrix3d") {
        TransformOp::Matrix3D(identity4())
    } else {
        return None;
    };
    let eval = EvalContext::default();
    let ops = parse_transform_list(f.text, &eval, limits)?;
    if is_from {
        interpolate_ops(&ops, &[identity], progress)
    } else {
        interpolate_ops(&[identity], &ops, progress)
    }
}

/// Interpolate two computed `transform` texts.
pub(super) fn interpolate_transform(
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    let a = parse_list(from)?;
    let b = parse_list(to)?;
    if a.is_empty() && b.is_empty() {
        return Some("none".to_owned());
    }
    let count = a.len().max(b.len());
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let text = match (a.get(index), b.get(index)) {
            (Some(fa), Some(fb)) => match pair_text(fa, fb, progress, limits) {
                Some(text) => text,
                None => {
                    out.push(matrix_tail(&a[index..], &b[index..], progress, limits)?);
                    return Some(out.join(" "));
                }
            },
            (Some(f), None) => identity_text(f, progress, limits, true)?,
            (None, Some(f)) => identity_text(f, progress, limits, false)?,
            (None, None) => continue,
        };
        out.push(text);
    }
    Some(out.join(" "))
}

fn lp_is_px(value: &TransformLength) -> bool {
    matches!(value, TransformLength::Lp(LengthPct::Px(_)))
}

fn composes_2d(op: &TransformOp) -> bool {
    match op {
        TransformOp::Translate(x, y) => lp_is_px(x) && lp_is_px(y),
        TransformOp::TranslateX(x) | TransformOp::TranslateY(x) => lp_is_px(x),
        TransformOp::TranslateZ(_)
        | TransformOp::Translate3D(..)
        | TransformOp::ScaleZ(_)
        | TransformOp::Scale3D(..)
        | TransformOp::RotateX(_)
        | TransformOp::RotateY(_)
        | TransformOp::Rotate3D(..)
        | TransformOp::Matrix3D(_)
        | TransformOp::Perspective(_) => false,
        _ => true,
    }
}

fn op_needs_box(op: &TransformOp) -> bool {
    match op {
        TransformOp::Translate(x, y) => !lp_is_px(x) || !lp_is_px(y),
        TransformOp::TranslateX(x) | TransformOp::TranslateY(x) => !lp_is_px(x),
        TransformOp::Translate3D(x, y, _) => !lp_is_px(x) || !lp_is_px(y),
        _ => false,
    }
}

fn ops_from(list: &[Func], limits: &StyleLimits) -> Option<Vec<TransformOp>> {
    let eval = EvalContext::default();
    let text = list.iter().map(|f| f.text).collect::<Vec<_>>().join(" ");
    parse_transform_list(&text, &eval, limits)
}

fn interpolate_ops(from: &[TransformOp], to: &[TransformOp], progress: f64) -> Option<String> {
    if from.iter().chain(to).any(op_needs_box) {
        return None;
    }
    let two_d = from.iter().all(composes_2d) && to.iter().all(composes_2d);
    if two_d {
        let a = compose_2d_matrix(from, 0.0, 0.0);
        let b = compose_2d_matrix(to, 0.0, 0.0);
        let matrix = interpolate_matrix_2d(a, b, progress)?;
        return Some(write_transform(&[TransformOp::Matrix(matrix)]));
    }
    let a = compose_4d_matrix(from, 0.0, 0.0);
    let b = compose_4d_matrix(to, 0.0, 0.0);
    let matrix = interpolate_matrix_3d(a, b, progress)?;
    Some(write_transform(&[TransformOp::Matrix3D(matrix)]))
}

fn matrix_tail(from: &[Func], to: &[Func], progress: f64, limits: &StyleLimits) -> Option<String> {
    let a = ops_from(from, limits)?;
    let b = ops_from(to, limits)?;
    interpolate_ops(&a, &b, progress)
}

struct Parts2D {
    translate: [f32; 2],
    rotate: f32,
    scale: [f32; 2],
    skew: f32,
}

fn decompose_2d(m: [f32; 6]) -> Option<Parts2D> {
    let [a, b, c, d, e, f] = m;
    let det = a * d - b * c;
    let sx = (a * a + b * b).sqrt();
    if sx < 1e-6 {
        return None;
    }
    let (a, b) = (a / sx, b / sx);
    let shear = a * c + b * d;
    let (c, d) = (c - a * shear, d - b * shear);
    let sy_mag = (c * c + d * d).sqrt();
    if sy_mag < 1e-6 {
        return None;
    }
    let sy = if det < 0.0 { -sy_mag } else { sy_mag };
    Some(Parts2D {
        translate: [e, f],
        rotate: b.atan2(a),
        scale: [sx, sy],
        skew: shear / sy,
    })
}

fn compose_2d(parts: &Parts2D) -> [f32; 6] {
    let (sin, cos) = parts.rotate.sin_cos();
    let [sx, sy] = parts.scale;
    [
        cos * sx,
        sin * sx,
        (cos * parts.skew - sin) * sy,
        (sin * parts.skew + cos) * sy,
        parts.translate[0],
        parts.translate[1],
    ]
}

fn interpolate_matrix_2d(a: [f32; 6], b: [f32; 6], progress: f64) -> Option<[f32; 6]> {
    let (pa, pb) = (decompose_2d(a)?, decompose_2d(b)?);
    let mix = |x: f32, y: f32| lerp(f64::from(x), f64::from(y), progress) as f32;
    let parts = Parts2D {
        translate: [
            mix(pa.translate[0], pb.translate[0]),
            mix(pa.translate[1], pb.translate[1]),
        ],
        rotate: lerp_angle(
            f64::from(pa.rotate),
            f64::from(pb.rotate),
            progress,
            std::f64::consts::TAU,
        ) as f32,
        scale: [mix(pa.scale[0], pb.scale[0]), mix(pa.scale[1], pb.scale[1])],
        skew: mix(pa.skew, pb.skew),
    };
    Some(compose_2d(&parts))
}

struct Parts3D {
    translate: [f32; 3],
    scale: [f32; 3],
    skew: [f32; 3],
    perspective: [f32; 4],
    quaternion: [f32; 4],
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn axpy3(a: [f32; 3], b: [f32; 3], k: f32) -> [f32; 3] {
    [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k]
}

fn normalize3(v: [f32; 3]) -> Option<[f32; 3]> {
    let len = dot3(v, v).sqrt();
    if len < 1e-12 {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}

fn column3(m: &[f32; 16], i: usize) -> [f32; 3] {
    [m[i * 4], m[i * 4 + 1], m[i * 4 + 2]]
}

fn decompose_3d(matrix: [f32; 16]) -> Option<Parts3D> {
    if matrix[15] == 0.0 {
        return None;
    }
    let w = matrix[15];
    let m = matrix.map(|v| v / w);
    let columns = [column3(&m, 0), column3(&m, 1), column3(&m, 2)];
    let det = dot3(columns[0], cross3(columns[1], columns[2]));
    if det == 0.0 {
        return None;
    }
    let translate = [m[12], m[13], m[14]];
    let perspective = if m[3] != 0.0 || m[7] != 0.0 || m[11] != 0.0 {
        let rows = [
            cross3(columns[1], columns[2]).map(|v| v / det),
            cross3(columns[2], columns[0]).map(|v| v / det),
            cross3(columns[0], columns[1]).map(|v| v / det),
        ];
        let rhs = [m[3], m[7], m[11], m[15]];
        let p = [0, 1, 2].map(|c| rhs[0] * rows[0][c] + rhs[1] * rows[1][c] + rhs[2] * rows[2][c]);
        let p3 = rhs[3]
            - (rhs[0] * dot3(rows[0], translate)
                + rhs[1] * dot3(rows[1], translate)
                + rhs[2] * dot3(rows[2], translate));
        [p[0], p[1], p[2], p3]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let mut rows = columns;
    let mut scale = [0.0f32; 3];
    let mut skew = [0.0f32; 3];
    scale[0] = dot3(rows[0], rows[0]).sqrt();
    rows[0] = normalize3(rows[0])?;
    skew[0] = dot3(rows[0], rows[1]);
    rows[1] = axpy3(rows[1], rows[0], -skew[0]);
    scale[1] = dot3(rows[1], rows[1]).sqrt();
    rows[1] = normalize3(rows[1])?;
    skew[0] /= scale[1];
    skew[1] = dot3(rows[0], rows[2]);
    rows[2] = axpy3(rows[2], rows[0], -skew[1]);
    skew[2] = dot3(rows[1], rows[2]);
    rows[2] = axpy3(rows[2], rows[1], -skew[2]);
    scale[2] = dot3(rows[2], rows[2]).sqrt();
    rows[2] = normalize3(rows[2])?;
    skew[1] /= scale[2];
    skew[2] /= scale[2];
    let pdum3 = cross3(rows[1], rows[2]);
    if dot3(rows[0], pdum3) < 0.0 {
        for i in 0..3 {
            scale[i] = -scale[i];
            rows[i] = [-rows[i][0], -rows[i][1], -rows[i][2]];
        }
    }
    let mut quaternion = [
        0.5 * (1.0 + rows[0][0] - rows[1][1] - rows[2][2]).max(0.0).sqrt(),
        0.5 * (1.0 - rows[0][0] + rows[1][1] - rows[2][2]).max(0.0).sqrt(),
        0.5 * (1.0 - rows[0][0] - rows[1][1] + rows[2][2]).max(0.0).sqrt(),
        0.5 * (1.0 + rows[0][0] + rows[1][1] + rows[2][2]).max(0.0).sqrt(),
    ];
    if rows[2][1] > rows[1][2] {
        quaternion[0] = -quaternion[0];
    }
    if rows[0][2] > rows[2][0] {
        quaternion[1] = -quaternion[1];
    }
    if rows[1][0] > rows[0][1] {
        quaternion[2] = -quaternion[2];
    }
    Some(Parts3D {
        translate,
        scale,
        skew,
        perspective,
        quaternion,
    })
}

fn normalize4(q: [f32; 4]) -> [f32; 4] {
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if len < 1e-9 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    [q[0] / len, q[1] / len, q[2] / len, q[3] / len]
}

fn slerp(a: [f32; 4], b: [f32; 4], progress: f64) -> [f32; 4] {
    let from = normalize4(a);
    let mut to = normalize4(b);
    let mut dot = from[0] * to[0] + from[1] * to[1] + from[2] * to[2] + from[3] * to[3];
    if dot < 0.0 {
        to = [-to[0], -to[1], -to[2], -to[3]];
        dot = -dot;
    }
    let dot = f64::from(dot).clamp(-1.0, 1.0);
    if dot > 0.9995 {
        let mixed =
            [0, 1, 2, 3].map(|i| lerp(f64::from(from[i]), f64::from(to[i]), progress) as f32);
        return normalize4(mixed);
    }
    let theta = dot.acos();
    let sin = theta.sin();
    let w = ((progress * theta).sin() / sin) as f32;
    let w0 = (((1.0 - progress) * theta).sin() / sin) as f32;
    [0, 1, 2, 3].map(|i| from[i] * w0 + to[i] * w)
}

fn recompose_3d(parts: &Parts3D) -> [f32; 16] {
    let mut m = identity4();
    for i in 0..4 {
        m[i * 4 + 3] = parts.perspective[i];
    }
    let mut translate = identity4();
    translate[12] = parts.translate[0];
    translate[13] = parts.translate[1];
    translate[14] = parts.translate[2];
    m = multiply_4x4(&translate, &m);
    let [x, y, z, w] = parts.quaternion;
    let mut rotate = identity4();
    rotate[0] = 1.0 - 2.0 * (y * y + z * z);
    rotate[1] = 2.0 * (x * y + z * w);
    rotate[2] = 2.0 * (x * z - y * w);
    rotate[4] = 2.0 * (x * y - z * w);
    rotate[5] = 1.0 - 2.0 * (x * x + z * z);
    rotate[6] = 2.0 * (y * z + x * w);
    rotate[8] = 2.0 * (x * z + y * w);
    rotate[9] = 2.0 * (y * z - x * w);
    rotate[10] = 1.0 - 2.0 * (x * x + y * y);
    m = multiply_4x4(&rotate, &m);
    let mut skew = identity4();
    skew[4] = parts.skew[0];
    skew[8] = parts.skew[1];
    skew[9] = parts.skew[2];
    m = multiply_4x4(&skew, &m);
    let mut scale = identity4();
    scale[0] = parts.scale[0];
    scale[5] = parts.scale[1];
    scale[10] = parts.scale[2];
    multiply_4x4(&scale, &m)
}

fn interpolate_matrix_3d(a: [f32; 16], b: [f32; 16], progress: f64) -> Option<[f32; 16]> {
    let pa = decompose_3d(a)?;
    let pb = decompose_3d(b)?;
    let mix = |x: f32, y: f32| lerp(f64::from(x), f64::from(y), progress) as f32;
    let parts = Parts3D {
        translate: [0, 1, 2].map(|i| mix(pa.translate[i], pb.translate[i])),
        scale: [0, 1, 2].map(|i| mix(pa.scale[i], pb.scale[i])),
        skew: [0, 1, 2].map(|i| mix(pa.skew[i], pb.skew[i])),
        perspective: [0, 1, 2, 3].map(|i| mix(pa.perspective[i], pb.perspective[i])),
        quaternion: slerp(pa.quaternion, pb.quaternion, progress),
    };
    Some(recompose_3d(&parts))
}

fn call_args(text: &str) -> Option<&str> {
    let open = text.find('(')?;
    text[open + 1..].strip_suffix(')')
}

fn property_call(input: &str, name: &str, identity: &str) -> Option<String> {
    let s = input.trim_ascii();
    if eq_ci(s, "none") {
        return Some(format!("{name}({identity})"));
    }
    let tokens: Vec<&str> = s.split_ascii_whitespace().collect();
    Some(match tokens.as_slice() {
        [x] => format!("{name}({x})"),
        [x, y] => format!("{name}({x}, {y})"),
        [x, y, z] => format!("{name}3d({x}, {y}, {z})"),
        _ => return None,
    })
}

fn property_result(
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
    name: &str,
) -> Option<String> {
    let identity = if name == "translate" { "0px" } else { "1" };
    let a = property_call(from, name, identity)?;
    let b = property_call(to, name, identity)?;
    let out = interpolate_transform(&a, &b, progress, limits)?;
    Some(call_args(&out)?.replace(", ", " "))
}

/// Interpolate two computed `translate` texts.
pub(super) fn interpolate_translate(
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    property_result(from, to, progress, limits, "translate")
}

/// Interpolate two computed `scale` texts.
pub(super) fn interpolate_scale(
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    property_result(from, to, progress, limits, "scale")
}

fn rotate_call(input: &str) -> Option<String> {
    let s = input.trim_ascii();
    if eq_ci(s, "none") {
        return Some("rotate(0deg)".to_owned());
    }
    let tokens: Vec<&str> = s.split_ascii_whitespace().collect();
    Some(match tokens.as_slice() {
        [angle] => format!("rotate({angle})"),
        [axis, angle] => format!("rotate{}({angle})", axis.to_ascii_uppercase()),
        [x, y, z, angle] => format!("rotate3d({x}, {y}, {z}, {angle})"),
        _ => return None,
    })
}

/// Interpolate two computed `rotate` texts.
pub(super) fn interpolate_rotate(
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    let a = rotate_call(from)?;
    let b = rotate_call(to)?;
    let out = interpolate_transform(&a, &b, progress, limits)?;
    let open = out.find('(')?;
    let args = call_args(&out)?.replace(", ", " ");
    let lower = out[..open].to_ascii_lowercase();
    Some(match lower.as_str() {
        "rotatex" => format!("x {args}"),
        "rotatey" => format!("y {args}"),
        "rotate" | "rotatez" | "rotate3d" => args,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{interpolate_rotate, interpolate_scale, interpolate_transform, interpolate_translate};
    use crate::limits::StyleLimits;

    fn at(from: &str, to: &str, progress: f64) -> Option<String> {
        interpolate_transform(from, to, progress, &StyleLimits::default())
    }

    #[test]
    fn interpolates_same_functions_at_every_progress() {
        let cases = [
            (0.0, "translateX(10px)"),
            (0.25, "translateX(15px)"),
            (1.0, "translateX(30px)"),
            (-0.5, "translateX(0px)"),
            (1.5, "translateX(40px)"),
        ];
        for (progress, expected) in cases {
            let out = at("translateX(10px)", "translateX(30px)", progress);
            assert_eq!(out.as_deref(), Some(expected));
        }
        assert_eq!(
            at("rotate(0deg)", "rotate(90deg)", 0.25).as_deref(),
            Some("rotate(22.5deg)")
        );
        assert_eq!(at("scale(1)", "scale(3)", 0.5).as_deref(), Some("scale(2)"));
    }

    #[test]
    fn none_uses_identity_functions() {
        assert_eq!(
            at("none", "translateX(20px) rotate(40deg)", 0.25).as_deref(),
            Some("translateX(5px) rotate(10deg)")
        );
        assert_eq!(at("scale(3)", "none", 0.5).as_deref(), Some("scale(2)"));
        assert_eq!(
            at("none", "translate(10px, 20px)", 0.5).as_deref(),
            Some("translate(5px, 10px)")
        );
    }

    #[test]
    fn related_functions_use_common_form() {
        assert_eq!(
            at("translateX(10px)", "translate(30px, 20px)", 0.5).as_deref(),
            Some("translate3d(20px, 10px, 0px)")
        );
        assert_eq!(
            at("scaleX(2)", "scale(4, 6)", 0.5).as_deref(),
            Some("scale3d(3, 3.5, 1)")
        );
        assert_eq!(
            at("rotate(0deg)", "rotateZ(90deg)", 0.5).as_deref(),
            Some("rotate(45deg)")
        );
    }

    #[test]
    fn unrelated_functions_fall_back_to_matrix() {
        assert_eq!(
            at("translateX(10px)", "rotate(90deg)", 0.5).as_deref(),
            Some("matrix(0.707107, 0.707107, -0.707107, 0.707107, 5, 0)")
        );
        assert_eq!(
            at("translateX(10px)", "rotate(90deg)", 0.0).as_deref(),
            Some("matrix(1, 0, 0, 1, 10, 0)")
        );
    }

    #[test]
    fn percentage_or_singular_matrix_is_discrete() {
        assert_eq!(at("none", "none", 0.5).as_deref(), Some("none"));
        assert_eq!(at("translateX(10%)", "rotate(90deg)", 0.5), None);
        assert_eq!(at("scale(0)", "rotate(90deg)", 0.5), None);
    }

    #[test]
    fn interpolates_individual_properties() {
        let limits = StyleLimits::default();
        let t = |from: &str, to: &str, p: f64| interpolate_translate(from, to, p, &limits);
        let r = |from: &str, to: &str, p: f64| interpolate_rotate(from, to, p, &limits);
        let s = |from: &str, to: &str, p: f64| interpolate_scale(from, to, p, &limits);
        assert_eq!(t("none", "10px 20px", 0.5).as_deref(), Some("5px 10px"));
        assert_eq!(t("10px", "30px 20px", 1.5).as_deref(), Some("40px 30px"));
        assert_eq!(r("none", "90deg", 0.25).as_deref(), Some("22.5deg"));
        assert_eq!(r("x 0deg", "x 90deg", 0.5).as_deref(), Some("x 45deg"));
        assert_eq!(s("none", "3", 0.5).as_deref(), Some("2"));
        assert_eq!(s("1 2", "1 4", 0.5).as_deref(), Some("1 3"));
    }

    #[test]
    fn none_pads_with_identity_matrix_and_perspective() {
        assert_eq!(
            at("none", "matrix(1, 0, 0, 1, 10, 20)", 0.5).as_deref(),
            Some("matrix(1, 0, 0, 1, 5, 10)")
        );
        assert_eq!(
            at(
                "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 30, 1)",
                "none",
                0.5
            )
            .as_deref(),
            Some("matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 5, 10, 15, 1)")
        );
        assert_eq!(
            at("none", "perspective(400px)", 0.5).as_deref(),
            Some("perspective(800px)")
        );
        assert_eq!(
            at("perspective(100px)", "perspective(400px)", 0.5).as_deref(),
            Some("perspective(160px)")
        );
    }

    #[test]
    fn interpolates_3d_matrix_tails() {
        assert_eq!(
            at("rotateY(0deg)", "rotateX(90deg)", 0.5).as_deref(),
            Some("matrix3d(1, 0, 0, 0, 0, 0.707107, 0.707107, 0, 0, -0.707107, 0.707107, 0, 0, 0, 0, 1)")
        );
        assert_eq!(
            at("rotateY(0deg)", "rotateX(90deg)", 0.0).as_deref(),
            Some("matrix(1, 0, 0, 1, 0, 0)")
        );
    }

    #[test]
    fn singular_3d_and_percentage_tails_stay_discrete() {
        assert_eq!(
            at(
                "none",
                "matrix3d(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1)",
                0.5
            ),
            None
        );
        assert_eq!(at("translateX(10%)", "rotateY(90deg)", 0.5), None);
    }
}
