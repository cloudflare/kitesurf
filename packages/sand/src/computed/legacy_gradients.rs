// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parsers and writers for the deprecated -webkit gradient forms.

use super::bg_filters::{
    corner_dir, format_ending_shape, gradient, position_pair, side_dir, stop_color,
    write_stop_color, BgImage, Env, GradientStop, InterpMethod, LineDir, SideDir, StopPos,
};
use super::serialize::{fmt_lp, fmt_num, fmt_stops};
use super::shapes::{function, parse_angle_deg_at_depth, split_tokens, Sep};
use super::types::{canon_f32, ColorRef, LengthPct};
use super::StylePool;
use crate::values::calc::strip_prefix_ci;

#[derive(Clone, Debug, PartialEq)]
pub struct Legacy {
    pub head: String,
    pub webkit: bool,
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

fn opposite(side: SideDir) -> SideDir {
    match side {
        SideDir::Top => SideDir::Bottom,
        SideDir::Right => SideDir::Left,
        SideDir::Bottom => SideDir::Top,
        SideDir::Left => SideDir::Right,
        SideDir::RightTop => SideDir::LeftBottom,
        SideDir::RightBottom => SideDir::LeftTop,
        SideDir::LeftBottom => SideDir::RightTop,
        SideDir::LeftTop => SideDir::RightBottom,
    }
}

fn prefixed_linear_dir(part: &str, env: &Env) -> Option<(String, String)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    if tokens.len() == 1 {
        if let Some(angle) = parse_angle_deg_at_depth(tokens[0], env.0, env.2, usize::from(env.3)) {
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
    let head = start.name().strip_prefix("to ").unwrap_or_default();
    Some((head.to_owned(), opposite(start).name().to_owned()))
}

fn with_legacy(mut image: BgImage, head: String, webkit: bool) -> Option<BgImage> {
    let (stops, legacy) = match &mut image {
        BgImage::LinearGradient { stops, legacy, .. }
        | BgImage::RadialGradient { stops, legacy, .. } => (stops, legacy),
        _ => return None,
    };
    if !webkit
        && stops
            .iter()
            .any(|stop| matches!(stop, GradientStop::Hint(_)))
    {
        return None;
    }
    *legacy = Some(Legacy { head, webkit });
    Some(image)
}

fn prefixed_name(kind: &str, repeating: bool) -> String {
    format!(
        "-webkit-{}{kind}-gradient(",
        if repeating { "repeating-" } else { "" }
    )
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
        None => ("top".to_owned(), String::new(), parts.as_slice()),
    };
    (!rest.is_empty()).then_some(())?;
    let standard = if standard.is_empty() {
        args.to_owned()
    } else {
        format!("{standard}, {}", rest.join(", "))
    };
    let image = gradient("linear-gradient", &standard, repeating, env, pool)?;
    with_legacy(
        image,
        format!("{}{head}", prefixed_name("linear", repeating)),
        false,
    )
}

type RadialShape = (&'static str, &'static str, &'static str);

fn radial_shape(tokens: &[&str]) -> Option<RadialShape> {
    (!tokens.is_empty() && tokens.len() <= 2).then_some(())?;
    let (mut shape, mut extent) = (None, None);
    for &token in tokens {
        let lower = token.to_ascii_lowercase();
        if lower == "circle" || lower == "ellipse" {
            let found = if lower == "circle" {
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
    let mut pos = None;
    if let Some(part) = parts.first() {
        let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
        if tokens.len() <= 2 {
            pos = position_pair(&tokens, env, pool);
        }
    }
    let mut idx = usize::from(pos.is_some());
    let shape = parts.get(idx).and_then(|part| {
        let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
        radial_shape(&tokens)
    });
    idx += usize::from(shape.is_some());
    let rest = parts.get(idx..).filter(|rest| !rest.is_empty())?;
    let mut head = match pos {
        Some(pos) => pair_text(pos, pool),
        None => "center".to_owned(),
    };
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
    let standard = if standard.is_empty() {
        stops
    } else {
        format!("{standard}, {stops}")
    };
    let image = gradient("radial-gradient", &standard, repeating, env, pool)?;
    with_legacy(
        image,
        format!("{}{head}", prefixed_name("radial", repeating)),
        false,
    )
}

fn legacy_point(part: &str, env: &Env) -> Option<([f32; 2], String)> {
    let tokens = split_tokens(part, Sep::Whitespace, env.2, false)?;
    let [x, y] = tokens.as_slice() else {
        return None;
    };
    let mut values = [0.0; 2];
    let mut text = String::new();
    for (index, token) in [x, y].iter().enumerate() {
        if index > 0 {
            text.push(' ');
        }
        let (value, piece) = if crate::ascii::eq_ci(token, "center") {
            (0.5, "50%".to_owned())
        } else if let Some(side) = side_dir(token) {
            let pct = if matches!(side, SideDir::Right | SideDir::Bottom) {
                100.0
            } else {
                0.0
            };
            (pct / 100.0, format!("{}%", fmt_num(pct)))
        } else {
            let percent = token.ends_with('%');
            let number = token.strip_suffix('%').unwrap_or(token);
            let value = crate::ascii::parse_css_f32(number).filter(|v| v.is_finite())?;
            let piece = format!("{}{}", fmt_num(value), if percent { "%" } else { "" });
            (if percent { value / 100.0 } else { value }, piece)
        };
        values[index] = value;
        text.push_str(&piece);
    }
    Some((values, text))
}

fn legacy_offset(token: &str) -> Option<LengthPct> {
    match token.strip_suffix('%') {
        Some(number) => crate::ascii::parse_css_f32(number).map(LengthPct::Pct),
        None => crate::ascii::parse_css_f32(token).map(|value| LengthPct::Pct(value * 100.0)),
    }
}

fn webkit_stops(parts: &[&str], env: &Env, pool: &mut StylePool) -> Option<Vec<GradientStop>> {
    let mut stops = Vec::with_capacity(parts.len());
    for &part in parts {
        let (name, inner) = function(part.trim_ascii())?;
        let (offset, color) = if crate::ascii::eq_ci(name, "color-stop") {
            let args = split_tokens(inner, Sep::Comma, env.2, true)?;
            (args.len() == 2).then_some(())?;
            (legacy_offset(args[0].trim_ascii())?, args[1].trim_ascii())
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
        let (start, start_text) = legacy_point(*parts.get(1)?, env)?;
        let (end, end_text) = legacy_point(*parts.get(2)?, env)?;
        let stops = webkit_stops(parts.get(3..)?, env, pool)?;
        let head = format!("linear, {start_text}, {end_text}");
        let (dx, dy) = (end[0] - start[0], end[1] - start[1]);
        let dir = if dx == 0.0 && dy == 0.0 {
            LineDir::Angle(180.0)
        } else {
            LineDir::Angle(canon_f32(dx.atan2(-dy).to_degrees().rem_euclid(360.0)))
        };
        let interp = InterpMethod::default_for(&stops);
        let image = BgImage::LinearGradient {
            dir,
            stops,
            repeating: false,
            interp,
            legacy: None,
        };
        return with_legacy(image, head, true);
    }
    if crate::ascii::eq_ci(kind, "radial") {
        let (start, start_text) = legacy_point(*parts.get(1)?, env)?;
        let r1 = crate::ascii::parse_css_f32(parts.get(2)?.trim_ascii())
            .filter(|v| v.is_finite() && *v >= 0.0)?;
        let (end, end_text) = legacy_point(*parts.get(3)?, env)?;
        let r2 = crate::ascii::parse_css_f32(parts.get(4)?.trim_ascii())
            .filter(|v| v.is_finite() && *v >= 0.0)?;
        let stops = webkit_stops(parts.get(5..)?, env, pool)?;
        let head = format!(
            "radial, {start_text}, {}, {end_text}, {}",
            fmt_num(r1),
            fmt_num(r2)
        );
        let pos = (
            LengthPct::Pct(end[0] * 100.0),
            LengthPct::Pct(end[1] * 100.0),
        );
        let centered =
            matches!(pos, (LengthPct::Pct(x), LengthPct::Pct(y)) if x == 50.0 && y == 50.0);
        let prelude = if centered {
            String::new()
        } else {
            format!("at {}", pair_text(pos, pool))
        };
        let interp = InterpMethod::default_for(&stops);
        let image = BgImage::RadialGradient {
            prelude,
            stops,
            repeating: false,
            interp,
            legacy: None,
        };
        return with_legacy(image, head, true);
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
                p if p == 0.0 => format!("from({color_text})"),
                p if p == 100.0 => format!("to({color_text})"),
                p => format!("color-stop({}, {color_text})", fmt_num(p / 100.0)),
            })
        })
        .collect();
    out.push_str(&items.join(", "));
}

pub(crate) fn write_legacy(
    legacy: &Legacy,
    stops: &[GradientStop],
    current: Option<ColorRef>,
    pool: &StylePool,
) -> String {
    let mut out = legacy.head.clone();
    if legacy.webkit && !stops.is_empty() {
        out.push_str(", ");
        write_webkit_stops(stops, current, pool, &mut out);
    } else if !legacy.webkit {
        out.push_str(", ");
        out.push_str(&fmt_stops(stops, current, pool));
    }
    out.push(')');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computed::bg_filters::parse_background_images;
    use crate::limits::StyleLimits;
    use crate::values::calc::EvalContext;

    fn computed(declaration: &str) -> String {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let cfg = crate::SandConfig::default();
        let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.append_child(dom.root(), node);
        let sheet = format!("div {{ background-image: {declaration} }}");
        let resolved = resolve_document(&dom, &media, &fonts, &cfg, &[&sheet]);
        resolved
            .pool
            .serialize_property(resolved.style_for(node.as_usize()), "background-image")
            .unwrap()
    }

    fn images(input: &str) -> Option<Vec<BgImage>> {
        parse_background_images(
            input,
            &EvalContext::default(),
            false,
            &StyleLimits::default(),
            &mut StylePool::new(),
        )
    }

    #[test]
    fn legacy_gradients_serialize_like_chrome() {
        for (input, expected) in [
            (
                "-webkit-linear-gradient(red, blue)",
                "-webkit-linear-gradient(top, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-linear-gradient(90deg, red, blue)",
                "-webkit-linear-gradient(90deg, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-repeating-linear-gradient(45deg, red, blue 20px)",
                "-webkit-repeating-linear-gradient(45deg, rgb(255, 0, 0), rgb(0, 0, 255) 20px)",
            ),
            (
                "-webkit-linear-gradient(bottom right, red, blue)",
                "-webkit-linear-gradient(right bottom, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-radial-gradient(circle, red, blue)",
                "-webkit-radial-gradient(center, circle cover, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-radial-gradient(left top, circle cover, red, blue)",
                "-webkit-radial-gradient(0% 0%, circle cover, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-radial-gradient(center, red, blue)",
                "-webkit-radial-gradient(50% 50%, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-gradient(linear, left top, right bottom, color-stop(0%, red), color-stop(100%, blue))",
                "-webkit-gradient(linear, 0% 0%, 100% 100%, from(rgb(255, 0, 0)), to(rgb(0, 0, 255)))",
            ),
            (
                "-webkit-gradient(radial, 50% 50%, 0, 50% 50%, 100, from(red), to(blue))",
                "-webkit-gradient(radial, 50% 50%, 0, 50% 50%, 100, from(rgb(255, 0, 0)), to(rgb(0, 0, 255)))",
            ),
            (
                "-webkit-gradient(linear, 0% 0%, 100% 0%, color-stop(20%, red), color-stop(80%, blue))",
                "-webkit-gradient(linear, 0% 0%, 100% 0%, color-stop(0.2, rgb(255, 0, 0)), color-stop(0.8, rgb(0, 0, 255)))",
            ),
            (
                "image-set(linear-gradient(red, blue) 1x)",
                "image-set(linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255)) 1dppx)",
            ),
            (
                "image-set(url(a.png) 1x, -webkit-linear-gradient(top, red, blue) 2x)",
                "image-set(url(\"a.png\") 1dppx, -webkit-linear-gradient(top, rgb(255, 0, 0), rgb(0, 0, 255)) 2dppx)",
            ),
            (
                "image-set(linear-gradient(red, blue) type(\"image/png\") 1x)",
                "image-set(linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255)) 1dppx type(\"image/png\"))",
            ),
        ] {
            assert_eq!(computed(input), expected, "{input}");
        }
    }

    #[test]
    fn legacy_gradients_reject_bad_forms() {
        for bad in [
            "-webkit-linear-gradient(to right, red, blue)",
            "-webkit-linear-gradient(center, red, blue)",
            "-webkit-linear-gradient(red, 50%, blue)",
            "-webkit-radial-gradient(left 10px top 20px, red, blue)",
            "-webkit-radial-gradient(circle 10px, red, blue)",
            "-webkit-gradient(linear, 0% 0%, 100% 0%, foo(red))",
            "image-set(none 1x)",
        ] {
            assert_eq!(images(bad), None, "{bad}");
        }
    }

    #[test]
    fn legacy_gradients_match_standard_geometry() {
        for (legacy_input, standard_input) in [
            (
                "-webkit-linear-gradient(90deg, red, blue)",
                "linear-gradient(0deg, red, blue)",
            ),
            (
                "-webkit-linear-gradient(top, red, blue)",
                "linear-gradient(to bottom, red, blue)",
            ),
            (
                "-webkit-linear-gradient(left top, red, blue)",
                "linear-gradient(to right bottom, red, blue)",
            ),
            (
                "-webkit-radial-gradient(circle, red, blue)",
                "radial-gradient(circle, red, blue)",
            ),
            (
                "-webkit-radial-gradient(left top, circle cover, red, blue)",
                "radial-gradient(circle at 0% 0%, red, blue)",
            ),
            (
                "-webkit-gradient(linear, 0% 0%, 100% 100%, from(red), to(blue))",
                "linear-gradient(135deg, red 0%, blue 100%)",
            ),
        ] {
            let legacy = images(legacy_input).unwrap().remove(0);
            let standard = images(standard_input).unwrap().remove(0);
            match (legacy, standard) {
                (
                    BgImage::LinearGradient {
                        dir: ld,
                        stops: ls,
                        repeating: lr,
                        interp: li,
                        ..
                    },
                    BgImage::LinearGradient {
                        dir: sd,
                        stops: ss,
                        repeating: sr,
                        interp: si,
                        ..
                    },
                ) => assert_eq!((ld, &ls, lr, li), (sd, &ss, sr, si), "{legacy_input}"),
                (
                    BgImage::RadialGradient {
                        prelude: lp,
                        stops: ls,
                        repeating: lr,
                        interp: li,
                        ..
                    },
                    BgImage::RadialGradient {
                        prelude: sp,
                        stops: ss,
                        repeating: sr,
                        interp: si,
                        ..
                    },
                ) => assert_eq!((lp, &ls, lr, li), (sp, &ss, sr, si), "{legacy_input}"),
                _ => panic!("kind mismatch for {legacy_input}"),
            }
        }
    }
}
