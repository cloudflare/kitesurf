// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG path data parsing and serialization for path().

use super::shapes::{ControlReference, ShapeCommand, ShapeControl};
use crate::computed::types::{canon_f32, LengthPct};
use crate::values::color::serialize::push_f32_css;

fn px(value: f32) -> LengthPct {
    LengthPct::Px(value)
}
fn control(x: f32, y: f32, reference: ControlReference) -> ShapeControl {
    ShapeControl::Relative(px(x), px(y), reference)
}

fn skip_wsp(bytes: &[u8], pos: &mut usize) -> bool {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    *pos < bytes.len()
}

fn sep(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    if bytes.get(*pos) == Some(&b',') {
        *pos += 1;
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
    }
}

fn number(bytes: &[u8], pos: &mut usize) -> Option<f32> {
    let mut i = *pos;
    let mut sign = 1.0f64;
    if matches!(bytes.get(i), Some(b'+' | b'-')) {
        if bytes[i] == b'-' {
            sign = -1.0;
        }
        i += 1;
    }
    let (mut value, mut digits) = (0.0f64, 0);
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        value = value * 10.0 + f64::from(bytes[i] - b'0');
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let start = i;
        let mut factor = 0.1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            value += f64::from(bytes[i] - b'0') * factor;
            factor *= 0.1;
            i += 1;
            digits += 1;
        }
        if i == start {
            return None;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        let mut exp_sign = 1.0f64;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            if bytes[i] == b'-' {
                exp_sign = -1.0;
            }
            i += 1;
        }
        let (mut exp, exp_start) = (0.0f64, i);
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            exp = exp * 10.0 + f64::from(bytes[i] - b'0');
            i += 1;
        }
        if i == exp_start {
            return None;
        }
        value *= 10.0f64.powf(exp * exp_sign);
    }
    let value = sign * value;
    if !value.is_finite() {
        return None;
    }
    *pos = i;
    Some(value.min(f32::MAX as f64).max(f32::MIN as f64) as f32)
}

fn coord(bytes: &[u8], pos: &mut usize) -> Option<(f32, f32)> {
    let x = number(bytes, pos)?;
    sep(bytes, pos);
    Some((x, number(bytes, pos)?))
}

fn flag(bytes: &[u8], pos: &mut usize) -> Option<bool> {
    let value = *bytes.get(*pos)?;
    *pos += 1;
    match value {
        b'0' => Some(false),
        b'1' => Some(true),
        _ => None,
    }
}

fn command(bytes: &[u8], pos: &mut usize, letter: u8) -> Option<ShapeCommand> {
    let abs = letter.is_ascii_uppercase();
    let reference = if abs {
        ControlReference::Origin
    } else {
        ControlReference::Start
    };
    Some(match letter {
        b'M' | b'm' | b'L' | b'l' => {
            let (x, y) = coord(bytes, pos)?;
            if matches!(letter, b'M' | b'm') {
                ShapeCommand::Move(abs, px(x), px(y))
            } else {
                ShapeCommand::Line(abs, px(x), px(y))
            }
        }
        b'H' | b'h' => ShapeCommand::HLine(abs, px(number(bytes, pos)?)),
        b'V' | b'v' => ShapeCommand::VLine(abs, px(number(bytes, pos)?)),
        b'C' | b'c' => {
            let (c1x, c1y) = coord(bytes, pos)?;
            sep(bytes, pos);
            let (c2x, c2y) = coord(bytes, pos)?;
            sep(bytes, pos);
            let (x, y) = coord(bytes, pos)?;
            ShapeCommand::CubicCurve(
                abs,
                px(x),
                px(y),
                control(c1x, c1y, reference),
                control(c2x, c2y, reference),
            )
        }
        b'S' | b's' => {
            let (c2x, c2y) = coord(bytes, pos)?;
            sep(bytes, pos);
            let (x, y) = coord(bytes, pos)?;
            ShapeCommand::SmoothCubic(abs, px(x), px(y), control(c2x, c2y, reference))
        }
        b'Q' | b'q' => {
            let (c1x, c1y) = coord(bytes, pos)?;
            sep(bytes, pos);
            let (x, y) = coord(bytes, pos)?;
            ShapeCommand::QuadCurve(abs, px(x), px(y), control(c1x, c1y, reference))
        }
        b'T' | b't' => {
            let (x, y) = coord(bytes, pos)?;
            ShapeCommand::SmoothQuad(abs, px(x), px(y))
        }
        b'A' | b'a' => {
            let (rx, ry) = coord(bytes, pos)?;
            sep(bytes, pos);
            let rotate = number(bytes, pos)?;
            sep(bytes, pos);
            let large = flag(bytes, pos)?;
            sep(bytes, pos);
            let cw = flag(bytes, pos)?;
            sep(bytes, pos);
            let (x, y) = coord(bytes, pos)?;
            ShapeCommand::Arc(abs, px(x), px(y), px(rx), Some(px(ry)), cw, large, rotate)
        }
        _ => return None,
    })
}

pub(crate) fn parse_svg_path(input: &str) -> Option<Vec<ShapeCommand>> {
    let mut commands = Vec::new();
    read_commands(input.as_bytes(), &mut commands)?;
    to_absolute(&mut commands);
    Some(commands)
}

fn relative_end(
    x: f32,
    y: f32,
    abs: &mut bool,
    cx: &mut LengthPct,
    cy: &mut LengthPct,
) -> (f32, f32) {
    if !*abs {
        *cx = px(x + coord_text(*cx));
        *cy = px(y + coord_text(*cy));
    }
    *abs = true;
    (coord_text(*cx), coord_text(*cy))
}

fn absolutize_control(control: &mut ShapeControl, x: f32, y: f32) {
    if let ShapeControl::Relative(cx, cy, reference) = *control {
        let (base_x, base_y) = match reference {
            ControlReference::Origin => (0.0, 0.0),
            ControlReference::Start | ControlReference::End => (x, y),
        };
        *control = ShapeControl::Absolute(px(base_x + coord_text(cx)), px(base_y + coord_text(cy)));
    }
}

fn to_absolute(commands: &mut [ShapeCommand]) {
    let (mut x, mut y, mut sx, mut sy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for command in commands {
        let (nx, ny) = match command {
            ShapeCommand::Close => (sx, sy),
            ShapeCommand::Move(abs, cx, cy) => {
                let end = relative_end(x, y, abs, cx, cy);
                sx = end.0;
                sy = end.1;
                end
            }
            ShapeCommand::Line(abs, cx, cy) => relative_end(x, y, abs, cx, cy),
            ShapeCommand::HLine(abs, cx) => (relative_end(x, y, abs, cx, &mut px(y)).0, y),
            ShapeCommand::VLine(abs, cy) => (x, relative_end(x, y, abs, &mut px(x), cy).1),
            ShapeCommand::CubicCurve(abs, cx, cy, c1, c2) => {
                let end = relative_end(x, y, abs, cx, cy);
                absolutize_control(c1, x, y);
                absolutize_control(c2, x, y);
                end
            }
            ShapeCommand::QuadCurve(abs, cx, cy, c) | ShapeCommand::SmoothCubic(abs, cx, cy, c) => {
                let end = relative_end(x, y, abs, cx, cy);
                absolutize_control(c, x, y);
                end
            }
            ShapeCommand::SmoothQuad(abs, cx, cy) | ShapeCommand::Arc(abs, cx, cy, ..) => {
                relative_end(x, y, abs, cx, cy)
            }
        };
        x = nx;
        y = ny;
    }
}

/// The commands of a `d` attribute, which keeps those before the first error.
pub(crate) fn parse_path_attr(input: &str) -> Vec<ShapeCommand> {
    let mut commands = Vec::new();
    let _ = read_commands(input.as_bytes(), &mut commands);
    commands
}

/// Appends the commands of `bytes`; `None` at the first error.
fn read_commands(bytes: &[u8], commands: &mut Vec<ShapeCommand>) -> Option<()> {
    let (mut pos, mut started) = (0, false);
    loop {
        if !skip_wsp(bytes, &mut pos) {
            break;
        }
        let letter = bytes[pos];
        pos += 1;
        if !letter.is_ascii_alphabetic() || (!started && !matches!(letter, b'M' | b'm')) {
            return None;
        }
        started = true;
        if matches!(letter, b'Z' | b'z') {
            commands.push(ShapeCommand::Close);
        } else {
            if !skip_wsp(bytes, &mut pos) {
                return None;
            }
            let mut current = letter;
            loop {
                commands.push(command(bytes, &mut pos, current)?);
                current = match current {
                    b'M' => b'L',
                    b'm' => b'l',
                    other => other,
                };
                if !skip_wsp(bytes, &mut pos) || bytes[pos].is_ascii_alphabetic() {
                    break;
                }
                if bytes[pos] == b',' {
                    pos += 1;
                    skip_wsp(bytes, &mut pos).then_some(())?;
                }
            }
        }
    }
    Some(())
}

fn coord_text(value: LengthPct) -> f32 {
    match value {
        LengthPct::Px(px) => px,
        _ => 0.0,
    }
}
fn control_xy(value: ShapeControl) -> (f32, f32) {
    match value {
        ShapeControl::Absolute(x, y) | ShapeControl::Relative(x, y, _) => {
            (coord_text(x), coord_text(y))
        }
    }
}
fn letter(upper: char, lower: char, abs: bool) -> char {
    if abs {
        upper
    } else {
        lower
    }
}

fn push_vals(out: &mut String, letter: char, values: &[f32]) {
    out.push(letter);
    for value in values {
        out.push(' ');
        push_f32_css(out, canon_f32(*value));
    }
}

pub(crate) fn write_svg_path(commands: &[ShapeCommand], out: &mut String) {
    for (index, command) in commands.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        match *command {
            ShapeCommand::Move(abs, x, y) => {
                push_vals(out, letter('M', 'm', abs), &[coord_text(x), coord_text(y)])
            }
            ShapeCommand::Line(abs, x, y) => {
                push_vals(out, letter('L', 'l', abs), &[coord_text(x), coord_text(y)])
            }
            ShapeCommand::HLine(abs, x) => push_vals(out, letter('H', 'h', abs), &[coord_text(x)]),
            ShapeCommand::VLine(abs, y) => push_vals(out, letter('V', 'v', abs), &[coord_text(y)]),
            ShapeCommand::CubicCurve(abs, x, y, c1, c2) => {
                let ((ax, ay), (bx, by)) = (control_xy(c1), control_xy(c2));
                push_vals(
                    out,
                    letter('C', 'c', abs),
                    &[ax, ay, bx, by, coord_text(x), coord_text(y)],
                );
            }
            ShapeCommand::QuadCurve(abs, x, y, c1) => {
                let (ax, ay) = control_xy(c1);
                push_vals(
                    out,
                    letter('Q', 'q', abs),
                    &[ax, ay, coord_text(x), coord_text(y)],
                );
            }
            ShapeCommand::SmoothCubic(abs, x, y, c2) => {
                let (ax, ay) = control_xy(c2);
                push_vals(
                    out,
                    letter('S', 's', abs),
                    &[ax, ay, coord_text(x), coord_text(y)],
                );
            }
            ShapeCommand::SmoothQuad(abs, x, y) => {
                push_vals(out, letter('T', 't', abs), &[coord_text(x), coord_text(y)])
            }
            ShapeCommand::Arc(abs, x, y, rx, ry, cw, large, rotate) => push_vals(
                out,
                letter('A', 'a', abs),
                &[
                    coord_text(rx),
                    ry.map_or(0.0, coord_text),
                    rotate,
                    f32::from(u8::from(large)),
                    f32::from(u8::from(cw)),
                    coord_text(x),
                    coord_text(y),
                ],
            ),
            ShapeCommand::Close => out.push('Z'),
        }
    }
}
