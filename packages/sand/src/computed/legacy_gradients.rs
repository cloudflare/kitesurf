// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsers and writers for the deprecated -webkit gradient forms.

use super::bg_filters::{
    corner_dir, format_ending_shape, gradient, position_pair, side_dir, stop_color,
    write_stop_color, BgImage, Env, GradientStop, InterpMethod, LineDir, RadialShape, SideDir,
    StopPos,
};
use super::serialize::{fmt_lp, fmt_num, fmt_stops};
use super::shapes::{function, parse_angle_deg_at_depth, split_tokens, Sep};
use super::types::{ColorRef, LengthPct};
use super::StylePool;
use crate::values::calc::strip_prefix_ci;

/// Prefixed gradient geometry: stops run from `start` to `end`; with `radii`,
/// radial stops run from circle `start`/r1 to `end`/r2. Points are px or box %.
#[derive(Clone, Debug, PartialEq)]
pub enum Legacy {
    Prefixed {
        head: String,
    },
    Points {
        start: [LengthPct; 2],
        end: [LengthPct; 2],
        radii: Option<[f32; 2]>,
    },
}

pub(crate) fn parse(rest: &str, args: &str, env: &Env, pool: &mut StylePool) -> Option<BgImage> {
    if crate::ascii::eq_ci(rest, "gradient") {
        return webkit_gradient(args, env, pool);
    }
    let (repeating, base) = match strip_prefix_ci(rest, "repeating-") {
        Some(base) => (true, base),
        None => (false, rest),
    };
    if crate::ascii::eq_ci(base, "linear-gradient") {
        return prefixed_linear(args, repeating, env, pool);
    }
    if crate::ascii::eq_ci(base, "radial-gradient") {
        return prefixed_radial(args, repeating, env, pool);
    }
    None
}

const LINEAR_SIDES: [(SideDir, &str, &str); 8] = [
    (SideDir::Top, "top", "to bottom"),
    (SideDir::Right, "right", "to left"),
    (SideDir::Bottom, "bottom", "to top"),
    (SideDir::Left, "left", "to right"),
    (SideDir::RightTop, "right top", "to left bottom"),
    (SideDir::RightBottom, "right bottom", "to left top"),
    (SideDir::LeftBottom, "left bottom", "to right top"),
    (SideDir::LeftTop, "left top", "to right bottom"),
];

fn prefixed_linear_dir(part: &str, env: &Env) -> Option<(String, String)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    if let [token] = tokens.as_slice() {
        if let Some(angle) = parse_angle_deg_at_depth(token, env.0, env.2, usize::from(env.3)) {
            let standard = (90.0 - angle).rem_euclid(360.0);
            return Some((
                format!("{}deg", fmt_num(angle)),
                format!("{}deg", fmt_num(standard)),
            ));
        }
    }
    let start = match tokens.as_slice() {
        [one] => side_dir(one)?,
        [a, b] => corner_dir(a, b)?,
        _ => return None,
    };
    let (_, head, standard) = LINEAR_SIDES.iter().find(|(side, _, _)| *side == start)?;
    Some(((*head).to_owned(), (*standard).to_owned()))
}

fn with_legacy(mut image: BgImage, new: Legacy) -> Option<BgImage> {
    let (stops, legacy) = match &mut image {
        BgImage::LinearGradient { stops, legacy, .. }
        | BgImage::RadialGradient { stops, legacy, .. } => (stops, legacy),
        _ => return None,
    };
    if matches!(new, Legacy::Prefixed { .. })
        && stops
            .iter()
            .any(|stop| matches!(stop, GradientStop::Hint(_)))
    {
        return None;
    }
    *legacy = Some(new);
    Some(image)
}

fn prefixed_name(kind: &str, repeating: bool) -> String {
    let repeating = if repeating { "repeating-" } else { "" };
    format!("-webkit-{repeating}{kind}-gradient(")
}

fn prefixed_linear(
    args: &str,
    repeating: bool,
    env: &Env,
    pool: &mut StylePool,
) -> Option<BgImage> {
    let parts = split_tokens(args, Sep::Comma, env.2, true)?;
    let first = *parts.first()?;
    let (head, standard, rest) = match prefixed_linear_dir(first, env) {
        Some((head, standard)) => (head, standard, parts.get(1..)?),
        None => ("top".to_owned(), "180deg".to_owned(), parts.as_slice()),
    };
    (!rest.is_empty()).then_some(())?;
    let standard = format!("{standard}, {}", rest.join(", "));
    let image = gradient("linear-gradient", &standard, repeating, env, pool)?;
    let head = format!("{}{head}", prefixed_name("linear", repeating));
    with_legacy(image, Legacy::Prefixed { head })
}

fn radial_shape(tokens: &[&str]) -> Option<(&'static str, &'static str, &'static str)> {
    (!tokens.is_empty() && tokens.len() <= 2).then_some(())?;
    let (mut shape, mut extent) = (None, None);
    for &token in tokens {
        let lower = token.to_ascii_lowercase();
        if crate::ascii::eq_ci(token, "circle") || crate::ascii::eq_ci(token, "ellipse") {
            let found = if crate::ascii::eq_ci(token, "circle") {
                "circle"
            } else {
                "ellipse"
            };
            (shape.replace(found).is_none()).then_some(())?;
        } else {
            let found = match lower.as_str() {
                "closest-side" => ("closest-side", "closest-side"),
                "closest-corner" => ("closest-corner", "closest-corner"),
                "farthest-side" => ("farthest-side", "farthest-side"),
                "farthest-corner" => ("farthest-corner", "farthest-corner"),
                "contain" => ("contain", "closest-side"),
                "cover" => ("cover", "farthest-corner"),
                _ => return None,
            };
            (extent.replace(found).is_none()).then_some(())?;
        }
    }
    let (legacy, standard) = extent.unwrap_or(("cover", "farthest-corner"));
    Some((shape.unwrap_or("ellipse"), legacy, standard))
}

fn pair_text(pos: (LengthPct, LengthPct), pool: &StylePool) -> String {
    format!("{} {}", fmt_lp(pool, pos.0), fmt_lp(pool, pos.1))
}

fn prefixed_radial(
    args: &str,
    repeating: bool,
    env: &Env,
    pool: &mut StylePool,
) -> Option<BgImage> {
    let parts = split_tokens(args, Sep::Comma, env.2, true)?;
    let first_tokens = parts
        .first()
        .and_then(|part| split_tokens(part, Sep::Whitespace, env.2, false))
        .filter(|tokens| tokens.len() <= 2);
    let pos = first_tokens.and_then(|tokens| position_pair(&tokens, env, pool));
    let mut idx = usize::from(pos.is_some());
    let shape = parts.get(idx).and_then(|part| {
        let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
        radial_shape(&tokens)
    });
    idx += usize::from(shape.is_some());
    let rest = parts.get(idx..).filter(|rest| !rest.is_empty())?;
    let mut head = pos.map_or_else(|| "center".to_owned(), |pos| pair_text(pos, pool));
    let mut standard = String::new();
    if let Some((shape_name, legacy_extent, standard_extent)) = shape {
        head.push_str(&format!(", {shape_name} {legacy_extent}"));
        standard = format_ending_shape(&[shape_name, standard_extent], env, pool);
    }
    if let Some(pos) = pos {
        if !matches!(pos, (LengthPct::Pct(x), LengthPct::Pct(y)) if x == 50.0 && y == 50.0) {
            if !standard.is_empty() {
                standard.push(' ');
            }
            standard.push_str(&format!("at {}", pair_text(pos, pool)));
        }
    }
    let stops = rest.join(", ");
    let head_part = if standard.is_empty() {
        "at center".to_owned()
    } else {
        standard
    };
    let standard = format!("{head_part}, {stops}");
    let image = gradient("radial-gradient", &standard, repeating, env, pool)?;
    let head = format!("{}{head}", prefixed_name("radial", repeating));
    with_legacy(image, Legacy::Prefixed { head })
}

fn legacy_point(part: &str, env: &Env) -> Option<[LengthPct; 2]> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let [x, y] = tokens.as_slice() else {
        return None;
    };
    let mut values = [LengthPct::Pct(0.0); 2];
    for (index, token) in [x, y].iter().enumerate() {
        values[index] = if crate::ascii::eq_ci(token, "center") {
            LengthPct::Pct(50.0)
        } else if let Some(side) = side_dir(token) {
            let pct = if matches!(side, SideDir::Right | SideDir::Bottom) {
                100.0
            } else {
                0.0
            };
            LengthPct::Pct(pct)
        } else if let Some(number) = token.strip_suffix('%') {
            let value = crate::ascii::parse_css_f32(number).filter(|v| v.is_finite())?;
            LengthPct::Pct(value)
        } else {
            let value = crate::ascii::parse_css_f32(token).filter(|v| v.is_finite())?;
            LengthPct::Px(value)
        };
    }
    Some(values)
}

fn webkit_stops(parts: &[&str], env: &Env, pool: &mut StylePool) -> Option<Vec<GradientStop>> {
    let mut stops = Vec::with_capacity(parts.len());
    for &part in parts {
        let (name, inner) = function(part.trim_ascii())?;
        let (offset, color) = if crate::ascii::eq_ci(name, "color-stop") {
            let args = split_tokens(inner, Sep::Comma, env.2, true)?;
            (args.len() == 2).then_some(())?;
            let offset = args[0].trim_ascii();
            let offset = match offset.strip_suffix('%') {
                Some(number) => LengthPct::Pct(crate::ascii::parse_css_f32(number)?),
                None => LengthPct::Pct(crate::ascii::parse_css_f32(offset)? * 100.0),
            };
            (offset, args[1].trim_ascii())
        } else if crate::ascii::eq_ci(name, "from") {
            (LengthPct::Pct(0.0), inner)
        } else if crate::ascii::eq_ci(name, "to") {
            (LengthPct::Pct(100.0), inner)
        } else {
            return None;
        };
        stops.push(GradientStop::Stop {
            color: stop_color(color, env, pool)?,
            position: Some(StopPos::Lp(offset)),
        });
    }
    Some(stops)
}

fn webkit_gradient(args: &str, env: &Env, pool: &mut StylePool) -> Option<BgImage> {
    let parts = split_tokens(args, Sep::Comma, env.2, true)?;
    let kind = *parts.first()?;
    if crate::ascii::eq_ci(kind, "linear") {
        let start = legacy_point(parts.get(1)?, env)?;
        let end = legacy_point(parts.get(2)?, env)?;
        let stops = webkit_stops(parts.get(3..)?, env, pool)?;
        let interp = InterpMethod::default_for(&stops);
        return Some(BgImage::LinearGradient {
            dir: LineDir::Angle(180.0),
            stops,
            repeating: false,
            interp,
            legacy: Some(Legacy::Points {
                start,
                end,
                radii: None,
            }),
        });
    }
    if crate::ascii::eq_ci(kind, "radial") {
        let start = legacy_point(parts.get(1)?, env)?;
        let r1 = crate::ascii::parse_css_f32(parts.get(2)?.trim_ascii())
            .filter(|v| v.is_finite() && *v >= 0.0)?;
        let end = legacy_point(parts.get(3)?, env)?;
        let r2 = crate::ascii::parse_css_f32(parts.get(4)?.trim_ascii())
            .filter(|v| v.is_finite() && *v >= 0.0)?;
        let stops = webkit_stops(parts.get(5..)?, env, pool)?;
        let interp = InterpMethod::default_for(&stops);
        let legacy = Legacy::Points {
            start,
            end,
            radii: Some([r1, r2]),
        };
        return Some(BgImage::RadialGradient {
            shape: RadialShape::default(),
            position: None,
            stops,
            repeating: false,
            interp,
            legacy: Some(legacy),
        });
    }
    None
}

fn write_webkit_stops(
    stops: &[GradientStop],
    current: Option<ColorRef>,
    pool: &StylePool,
    out: &mut String,
) {
    let items: Vec<String> = stops
        .iter()
        .filter_map(|stop| {
            let GradientStop::Stop { color, position } = stop else {
                return None;
            };
            let pct = match position {
                Some(StopPos::Lp(LengthPct::Pct(pct))) => *pct,
                _ => 0.0,
            };
            let mut color_text = String::new();
            write_stop_color(*color, current, pool, &mut color_text);
            Some(match pct {
                0.0 => format!("from({color_text})"),
                100.0 => format!("to({color_text})"),
                p => format!("color-stop({}, {color_text})", fmt_num(p / 100.0)),
            })
        })
        .collect();
    out.push_str(&items.join(", "));
}

fn write_point(point: [LengthPct; 2], out: &mut String) {
    for (index, lp) in point.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let (value, suffix) = match lp {
            LengthPct::Pct(pct) => (*pct, "%"),
            LengthPct::Px(px) => (*px, ""),
            _ => (0.0, ""),
        };
        out.push_str(&fmt_num(value));
        out.push_str(suffix);
    }
}

pub(crate) fn write_legacy(
    legacy: &Legacy,
    stops: &[GradientStop],
    current: Option<ColorRef>,
    pool: &StylePool,
) -> String {
    let mut out = String::new();
    match legacy {
        Legacy::Prefixed { head } => {
            out.push_str(&format!("{head}, {}", fmt_stops(stops, current, pool)));
        }
        Legacy::Points { start, end, radii } => {
            let kind = if radii.is_some() { "radial" } else { "linear" };
            out.push_str(&format!("-webkit-gradient({kind}, "));
            write_point(*start, &mut out);
            out.push_str(", ");
            if let Some([r1, r2]) = radii {
                out.push_str(&format!("{}, ", fmt_num(*r1)));
                write_point(*end, &mut out);
                out.push_str(&format!(", {}", fmt_num(*r2)));
            } else {
                write_point(*end, &mut out);
            }
            if !stops.is_empty() {
                out.push_str(", ");
                write_webkit_stops(stops, current, pool, &mut out);
            }
        }
    }
    out.push(')');
    out
}

#[cfg(test)]
mod tests;
