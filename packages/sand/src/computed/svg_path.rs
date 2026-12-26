// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG path data parsing and serialization for path().

use super::shapes::{ControlReference, ShapeCommand, ShapeControl};
use crate::computed::serialize::fmt_num;
use crate::computed::types::LengthPct;

#[rustfmt::skip] fn px(value: f32) -> LengthPct { LengthPct::Px(value) }
#[rustfmt::skip] fn control(x: f32, y: f32, reference: ControlReference) -> ShapeControl { ShapeControl::Relative(px(x), px(y), reference) }

#[rustfmt::skip]
fn skip_wsp(bytes: &[u8], pos: &mut usize) -> bool {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() { *pos += 1; }
    *pos < bytes.len()
}

#[rustfmt::skip]
fn sep(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() { *pos += 1; }
    if bytes.get(*pos) == Some(&b',') {
        *pos += 1;
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() { *pos += 1; }
    }
}

#[rustfmt::skip]
fn number(bytes: &[u8], pos: &mut usize) -> Option<f32> {
    let mut i = *pos;
    let mut sign = 1.0f64;
    if matches!(bytes.get(i), Some(b'+' | b'-')) { if bytes[i] == b'-' { sign = -1.0; } i += 1; }
    let (mut value, mut digits) = (0.0f64, 0);
    while i < bytes.len() && bytes[i].is_ascii_digit() { value = value * 10.0 + f64::from(bytes[i] - b'0'); i += 1; digits += 1; }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let start = i;
        let mut factor = 0.1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            value += f64::from(bytes[i] - b'0') * factor; factor *= 0.1; i += 1; digits += 1;
        }
        if i == start { return None; }
    }
    if digits == 0 { return None; }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        let mut exp_sign = 1.0f64;
        if matches!(bytes.get(i), Some(b'+' | b'-')) { if bytes[i] == b'-' { exp_sign = -1.0; } i += 1; }
        let mut exp = 0.0f64;
        while i < bytes.len() && bytes[i].is_ascii_digit() { exp = exp * 10.0 + f64::from(bytes[i] - b'0'); i += 1; }
        value *= 10.0f64.powf(exp * exp_sign);
    }
    let value = sign * value;
    if !value.is_finite() { return None; }
    *pos = i;
    Some(value.min(f32::MAX as f64).max(f32::MIN as f64) as f32)
}

#[rustfmt::skip]
fn coord(bytes: &[u8], pos: &mut usize) -> Option<(f32, f32)> {
    let x = number(bytes, pos)?; sep(bytes, pos); Some((x, number(bytes, pos)?))
}

#[rustfmt::skip]
fn flag(bytes: &[u8], pos: &mut usize) -> Option<bool> {
    let value = *bytes.get(*pos)?; *pos += 1;
    match value { b'0' => Some(false), b'1' => Some(true), _ => None }
}

#[rustfmt::skip]
fn command(bytes: &[u8], pos: &mut usize, letter: u8) -> Option<ShapeCommand> {
    let abs = letter.is_ascii_uppercase();
    let reference = if abs { ControlReference::Origin } else { ControlReference::Start };
    Some(match letter {
        b'M' | b'm' | b'L' | b'l' => {
            let (x, y) = coord(bytes, pos)?;
            if matches!(letter, b'M' | b'm') { ShapeCommand::Move(abs, px(x), px(y)) } else { ShapeCommand::Line(abs, px(x), px(y)) }
        }
        b'H' | b'h' => ShapeCommand::HLine(abs, px(number(bytes, pos)?)),
        b'V' | b'v' => ShapeCommand::VLine(abs, px(number(bytes, pos)?)),
        b'C' | b'c' => {
            let (c1x, c1y) = coord(bytes, pos)?; sep(bytes, pos);
            let (c2x, c2y) = coord(bytes, pos)?; sep(bytes, pos);
            let (x, y) = coord(bytes, pos)?;
            ShapeCommand::CubicCurve(abs, px(x), px(y), control(c1x, c1y, reference), control(c2x, c2y, reference))
        }
        b'S' | b's' => {
            let (c2x, c2y) = coord(bytes, pos)?; sep(bytes, pos); let (x, y) = coord(bytes, pos)?;
            ShapeCommand::SmoothCubic(abs, px(x), px(y), control(c2x, c2y, reference))
        }
        b'Q' | b'q' => {
            let (c1x, c1y) = coord(bytes, pos)?; sep(bytes, pos); let (x, y) = coord(bytes, pos)?;
            ShapeCommand::QuadCurve(abs, px(x), px(y), control(c1x, c1y, reference))
        }
        b'T' | b't' => { let (x, y) = coord(bytes, pos)?; ShapeCommand::SmoothQuad(abs, px(x), px(y)) }
        b'A' | b'a' => {
            let (rx, ry) = coord(bytes, pos)?; sep(bytes, pos);
            let rotate = number(bytes, pos)?; sep(bytes, pos);
            let large = flag(bytes, pos)?; sep(bytes, pos);
            let cw = flag(bytes, pos)?; sep(bytes, pos);
            let (x, y) = coord(bytes, pos)?;
            ShapeCommand::Arc(abs, px(x), px(y), px(rx), Some(px(ry)), cw, large, rotate)
        }
        _ => return None,
    })
}

#[rustfmt::skip]
pub(crate) fn parse_svg_path(input: &str, limit: usize) -> Option<Vec<ShapeCommand>> {
    let bytes = input.as_bytes();
    let (mut commands, mut pos, mut started) = (Vec::new(), 0, false);
    loop {
        if !skip_wsp(bytes, &mut pos) { break; }
        let letter = bytes[pos]; pos += 1;
        if !letter.is_ascii_alphabetic() || (!started && !matches!(letter, b'M' | b'm')) { return None; }
        started = true;
        if matches!(letter, b'Z' | b'z') { commands.push(ShapeCommand::Close); }
        else {
            if !skip_wsp(bytes, &mut pos) { return None; }
            let mut current = letter;
            loop {
                commands.push(command(bytes, &mut pos, current)?);
                if commands.len() > limit { return None; }
                current = match current { b'M' => b'L', b'm' => b'l', other => other };
                if !skip_wsp(bytes, &mut pos) || bytes[pos].is_ascii_alphabetic() { break; }
                if bytes[pos] == b',' { pos += 1; skip_wsp(bytes, &mut pos).then_some(())?; }
            }
        }
        if commands.len() > limit { return None; }
    }
    Some(commands)
}

#[rustfmt::skip] fn coord_text(value: LengthPct) -> f32 { match value { LengthPct::Px(px) => px, _ => 0.0 } }
#[rustfmt::skip] fn control_xy(value: ShapeControl) -> (f32, f32) { match value { ShapeControl::Absolute(x, y) | ShapeControl::Relative(x, y, _) => (coord_text(x), coord_text(y)) } }
#[rustfmt::skip] fn letter(upper: char, lower: char, abs: bool) -> char { if abs { upper } else { lower } }

#[rustfmt::skip]
pub(crate) fn write_svg_path(commands: &[ShapeCommand], out: &mut String) {
    for (index, command) in commands.iter().enumerate() {
        if index > 0 { out.push(' '); }
        match *command {
            ShapeCommand::Move(abs, x, y) => out.push_str(&format!("{} {} {}", letter('M', 'm', abs), fmt_num(coord_text(x)), fmt_num(coord_text(y)))),
            ShapeCommand::Line(abs, x, y) => out.push_str(&format!("{} {} {}", letter('L', 'l', abs), fmt_num(coord_text(x)), fmt_num(coord_text(y)))),
            ShapeCommand::HLine(abs, x) => out.push_str(&format!("{} {}", letter('H', 'h', abs), fmt_num(coord_text(x)))),
            ShapeCommand::VLine(abs, y) => out.push_str(&format!("{} {}", letter('V', 'v', abs), fmt_num(coord_text(y)))),
            ShapeCommand::CubicCurve(abs, x, y, c1, c2) => {
                let ((ax, ay), (bx, by)) = (control_xy(c1), control_xy(c2));
                out.push_str(&format!("{} {} {} {} {} {} {}", letter('C', 'c', abs), fmt_num(ax), fmt_num(ay), fmt_num(bx), fmt_num(by), fmt_num(coord_text(x)), fmt_num(coord_text(y))));
            }
            ShapeCommand::QuadCurve(abs, x, y, c1) => {
                let (ax, ay) = control_xy(c1);
                out.push_str(&format!("{} {} {} {} {}", letter('Q', 'q', abs), fmt_num(ax), fmt_num(ay), fmt_num(coord_text(x)), fmt_num(coord_text(y))));
            }
            ShapeCommand::SmoothCubic(abs, x, y, c2) => {
                let (ax, ay) = control_xy(c2);
                out.push_str(&format!("{} {} {} {} {}", letter('S', 's', abs), fmt_num(ax), fmt_num(ay), fmt_num(coord_text(x)), fmt_num(coord_text(y))));
            }
            ShapeCommand::SmoothQuad(abs, x, y) => out.push_str(&format!("{} {} {}", letter('T', 't', abs), fmt_num(coord_text(x)), fmt_num(coord_text(y)))),
            ShapeCommand::Arc(abs, x, y, rx, ry, cw, large, rotate) => out.push_str(&format!(
                "{} {} {} {} {} {} {} {}", letter('A', 'a', abs), fmt_num(coord_text(rx)), fmt_num(ry.map_or(0.0, coord_text)), fmt_num(rotate), u8::from(large), u8::from(cw), fmt_num(coord_text(x)), fmt_num(coord_text(y)))),
            ShapeCommand::Close => out.push('Z'),
        }
    }
}
