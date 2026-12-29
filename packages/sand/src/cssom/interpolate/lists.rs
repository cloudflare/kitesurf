// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interpolation of shadow, filter, background and clip-path value lists.

use super::{interpolate_color_text, interpolate_length, interpolate_number, split_top_level};
use crate::ascii::{eq_ci, eq_ci_any};
use crate::computed::{shapes, StylePool};
use crate::limits::StyleLimits;

type Limits = StyleLimits;
type Out = Option<String>;

const TRANSPARENT: &str = "rgba(0, 0, 0, 0)";

struct Shadow {
    color: String,
    lengths: Vec<String>,
    inset: bool,
}

fn parse_shadow(text: &str) -> Option<Shadow> {
    let mut tokens = split_top_level(text.trim_ascii(), true);
    let inset = matches!(tokens.last(), Some(t) if eq_ci(t, "inset"));
    if inset {
        tokens.pop();
    }
    let color = tokens.first()?.to_string();
    let lengths: Vec<String> = tokens[1..].iter().map(|t| (*t).to_owned()).collect();
    (!lengths.is_empty()).then_some(Shadow {
        color,
        lengths,
        inset,
    })
}

fn parse_shadows(text: &str) -> Option<Vec<Shadow>> {
    let text = text.trim_ascii();
    if text.is_empty() || eq_ci(text, "none") {
        return Some(Vec::new());
    }
    split_top_level(text, false)
        .into_iter()
        .map(parse_shadow)
        .collect()
}

fn interpolate_shadow(a: &Shadow, b: &Shadow, progress: f64, limits: &Limits) -> Out {
    if a.inset != b.inset || a.lengths.len() != b.lengths.len() {
        return None;
    }
    let mut out = interpolate_color_text(&a.color, &b.color, progress, limits)?;
    for (x, y) in a.lengths.iter().zip(&b.lengths) {
        out.push(' ');
        out.push_str(&interpolate_length(x, y, progress, limits)?);
    }
    out.push_str(if a.inset { " inset" } else { "" });
    Some(out)
}

pub(super) fn interpolate_shadows(from: &str, to: &str, progress: f64, limits: &Limits) -> Out {
    let (mut left, mut right) = (parse_shadows(from)?, parse_shadows(to)?);
    let count = left.len().max(right.len());
    if count == 0 {
        return Some("none".to_owned());
    }
    let length_count = left.first().or_else(|| right.first())?.lengths.len();
    let zero = || Shadow {
        color: TRANSPARENT.to_owned(),
        lengths: vec!["0px".to_owned(); length_count],
        inset: false,
    };
    left.resize_with(count, zero);
    right.resize_with(count, zero);
    let parts: Vec<_> = left
        .iter()
        .zip(&right)
        .map(|(a, b)| interpolate_shadow(a, b, progress, limits))
        .collect::<Option<_>>()?;
    Some(parts.join(", "))
}

fn parse_filters(text: &str) -> Option<Vec<(String, String)>> {
    if eq_ci(text.trim_ascii(), "none") {
        return Some(Vec::new());
    }
    let mut items = Vec::new();
    for token in split_top_level(text.trim_ascii(), true) {
        let open = token.find('(')?;
        let arg = token.strip_suffix(')')?.get(open + 1..)?;
        if eq_ci(&token[..open], "url") {
            return None;
        }
        items.push((token[..open].to_owned(), arg.to_owned()));
    }
    Some(items)
}

fn filter_identity(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "blur" => Some("0px"),
        "hue-rotate" => Some("0deg"),
        "brightness" | "contrast" | "saturate" => Some("1"),
        "grayscale" | "invert" | "opacity" | "sepia" => Some("0"),
        "drop-shadow" => Some("rgba(0, 0, 0, 0) 0px 0px 0px"),
        _ => None,
    }
}

fn interpolate_filter(name: &str, a: &str, b: &str, progress: f64, limits: &Limits) -> Out {
    let arg = if eq_ci(name, "drop-shadow") {
        let (left, right) = (parse_shadow(a)?, parse_shadow(b)?);
        interpolate_shadow(&left, &right, progress, limits)?
    } else if eq_ci(name, "blur") {
        interpolate_length(a, b, progress, limits)?
    } else if eq_ci(name, "hue-rotate") {
        let left = a.trim_ascii().strip_suffix("deg")?;
        let right = b.trim_ascii().strip_suffix("deg")?;
        let angle = interpolate_number(name, left, right, progress, limits)?;
        format!("{angle}deg")
    } else {
        interpolate_number(name, a.trim_ascii(), b.trim_ascii(), progress, limits)?
    };
    Some(format!("{name}({arg})"))
}

pub(super) fn interpolate_filters(from: &str, to: &str, progress: f64, limits: &Limits) -> Out {
    let (left, right) = (parse_filters(from)?, parse_filters(to)?);
    let count = left.len().max(right.len());
    if count == 0 {
        return Some("none".to_owned());
    }
    let mut parts = Vec::with_capacity(count);
    for index in 0..count {
        let (name, a, b) = match (left.get(index), right.get(index)) {
            (Some(a), Some(b)) if eq_ci(&a.0, &b.0) => (a.0.as_str(), a.1.as_str(), b.1.as_str()),
            (Some(a), None) => (a.0.as_str(), a.1.as_str(), filter_identity(&a.0)?),
            (None, Some(b)) => (b.0.as_str(), filter_identity(&b.0)?, b.1.as_str()),
            _ => return None,
        };
        parts.push(interpolate_filter(name, a, b, progress, limits)?);
    }
    Some(parts.join(" "))
}

pub(super) fn interpolate_background(from: &str, to: &str, progress: f64, limits: &Limits) -> Out {
    let left = split_top_level(from.trim_ascii(), false);
    let right = split_top_level(to.trim_ascii(), false);
    if left.is_empty() || right.is_empty() || left[0].is_empty() || right[0].is_empty() {
        return None;
    }
    let mut count = left.len().max(right.len());
    while count % left.len() != 0 || count % right.len() != 0 {
        count += 1;
    }
    let mut layers = Vec::with_capacity(count);
    for index in 0..count {
        let a = split_top_level(left[index % left.len()], true);
        let b = split_top_level(right[index % right.len()], true);
        if a.is_empty() || a.len() != b.len() {
            return None;
        }
        let parts = a
            .iter()
            .zip(&b)
            .map(|(x, y)| interpolate_length(x, y, progress, limits))
            .collect::<Option<Vec<_>>>()?;
        layers.push(parts.join(" "));
    }
    Some(layers.join(", "))
}

fn parse_shape(text: &str) -> Option<(&str, &str, &str)> {
    let text = text.trim_ascii();
    let open = text.find('(')?;
    let close = text.rfind(')').filter(|&close| close > open)?;
    let name = &text[..open];
    if !eq_ci_any(name, &["inset", "circle", "ellipse", "polygon"]) {
        return None;
    }
    Some((name, &text[open + 1..close], text[close + 1..].trim_ascii()))
}

fn interpolate_shape_args(a: &str, b: &str, progress: f64, limits: &Limits) -> Out {
    let (left, right) = (split_top_level(a, true), split_top_level(b, true));
    if left.len() != right.len() {
        return None;
    }
    let parts = left
        .iter()
        .zip(&right)
        .map(|(x, y)| match interpolate_length(x, y, progress, limits) {
            Some(value) => Some(value),
            None if x == y => Some((*x).to_owned()),
            None => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join(" "))
}

fn take_fill_rule(items: &mut Vec<&str>) -> Option<&'static str> {
    let first = *items.first()?;
    if !eq_ci_any(first, &["evenodd", "nonzero"]) {
        return None;
    }
    items.remove(0);
    if eq_ci(first, "evenodd") {
        return Some("evenodd");
    }
    Some("nonzero")
}

fn interpolate_polygon(a: &str, b: &str, progress: f64, limits: &Limits) -> Out {
    let (mut left, mut right) = (split_top_level(a, false), split_top_level(b, false));
    let (fill_a, fill_b) = (take_fill_rule(&mut left), take_fill_rule(&mut right));
    if fill_a != fill_b || left.len() != right.len() {
        return None;
    }
    let parts = left
        .iter()
        .zip(&right)
        .map(|(x, y)| interpolate_shape_args(x, y, progress, limits))
        .collect::<Option<Vec<_>>>()?;
    let mut out = fill_a.map_or_else(String::new, |fill| format!("{fill}, "));
    out.push_str(&parts.join(", "));
    Some(out)
}

fn expand_four<'a>(tokens: &[&'a str]) -> Option<[&'a str; 4]> {
    let a = *tokens.first()?;
    let b = *tokens.get(1).unwrap_or(&a);
    let c = *tokens.get(2).unwrap_or(&a);
    let d = *tokens.get(3).unwrap_or(&b);
    (tokens.len() <= 4).then_some([a, b, c, d])
}
fn inset_tokens<'a>(text: &'a str) -> Option<([&'a str; 4], [&'a str; 4], [&'a str; 4])> {
    let tokens = split_top_level(text, true);
    let at = tokens.iter().position(|t| eq_ci(t, "round"));
    let (edges, rest) = match at {
        Some(i) => (&tokens[..i], &tokens[i + 1..]),
        None => (&tokens[..], &[][..]),
    };
    let edges = expand_four(edges)?;
    if at.is_none() {
        return Some((edges, ["0px"; 4], ["0px"; 4]));
    }
    let (widths, heights) = match rest.iter().position(|t| *t == "/") {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, rest),
    };
    Some((edges, expand_four(widths)?, expand_four(heights)?))
}
fn interpolate_inset(from: &str, to: &str, progress: f64, limits: &Limits) -> Out {
    let (ea, wa, ha) = inset_tokens(from)?;
    let (eb, wb, hb) = inset_tokens(to)?;
    let edges = interpolate_shape_args(&ea.join(" "), &eb.join(" "), progress, limits)?;
    let widths = interpolate_shape_args(&wa.join(" "), &wb.join(" "), progress, limits)?;
    let heights = interpolate_shape_args(&ha.join(" "), &hb.join(" "), progress, limits)?;
    Some(format!("{edges} round {widths} / {heights}"))
}
fn radial_tokens<'a>(name: &str, text: &'a str) -> Option<(Vec<&'a str>, Vec<&'a str>)> {
    let tokens = split_top_level(text, true);
    let at = tokens.iter().position(|t| eq_ci(t, "at"));
    let count = if eq_ci(name, "circle") { 1 } else { 2 };
    let (radii, position) = match at {
        Some(i) => (&tokens[..i], tokens[i + 1..].to_vec()),
        None => (&tokens[..], Vec::new()),
    };
    if radii.len() != 0 && radii.len() != count || (at.is_some() && position.is_empty()) {
        return None;
    }
    if radii.is_empty() {
        return Some((vec!["closest-side"; count], position));
    }
    Some((radii.to_vec(), position))
}
fn interpolate_radial(name: &str, from: &str, to: &str, progress: f64, limits: &Limits) -> Out {
    let (ra, pa) = radial_tokens(name, from)?;
    let (rb, pb) = radial_tokens(name, to)?;
    let radii = interpolate_shape_args(&ra.join(" "), &rb.join(" "), progress, limits)?;
    let both_none = pa.is_empty() && pb.is_empty();
    let pa = pa.is_empty().then(|| vec!["50%", "50%"]).unwrap_or(pa);
    let pb = pb.is_empty().then(|| vec!["50%", "50%"]).unwrap_or(pb);
    let p = interpolate_shape_args(&pa.join(" "), &pb.join(" "), progress, limits)?;
    if both_none {
        return Some(radii);
    }
    Some(format!("{radii} at {p}"))
}
pub(super) fn interpolate_clip_path(from: &str, to: &str, progress: f64, limits: &Limits) -> Out {
    let (name, args_a, box_a) = parse_shape(from)?;
    let (name_b, args_b, box_b) = parse_shape(to)?;
    if !eq_ci(name, name_b) || !eq_ci(box_a, box_b) {
        return None;
    }
    let args = if eq_ci(name, "polygon") {
        interpolate_polygon(args_a, args_b, progress, limits)?
    } else if eq_ci(name, "inset") {
        interpolate_inset(args_a, args_b, progress, limits)?
    } else {
        interpolate_radial(name, args_a, args_b, progress, limits)?
    };
    let space = if box_a.is_empty() { "" } else { " " };
    let shape = format!("{name}({args}){space}{box_a}");
    let mut pool = StylePool::new();
    let eval = crate::values::calc::EvalContext::default();
    match shapes::parse_clip_path(&shape, &eval, limits, &mut pool) {
        Some(spec) => Some(shapes::write_clip_path(&pool, Some(&spec))),
        None => Some(shape),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(actual: Out, expected: &str) {
        assert_eq!(actual.as_deref(), Some(expected));
    }

    #[test]
    fn interpolates_value_lists() {
        let from = "rgb(0, 0, 0) 0px 0px 0px 0px";
        let to = "rgb(255, 255, 255) 100px 100px 100px 100px";
        let run = |p: f64| interpolate_shadows(from, to, p, &Limits::default());
        check(run(0.0), from);
        check(run(0.25), "rgb(64, 64, 64) 25px 25px 25px 25px");
        check(run(1.0), to);
        check(run(-0.5), "rgb(0, 0, 0) -50px -50px -50px -50px");
        check(run(1.5), "rgb(255, 255, 255) 150px 150px 150px 150px");
        let inset = "rgb(0, 0, 0) 0px 0px 0px 0px inset";
        let bad = interpolate_shadows(inset, from, 0.5, &Limits::default());
        assert_eq!(bad, None);

        let from = "blur(0px) brightness(1)";
        let to = "blur(4px) brightness(2) hue-rotate(90deg)";
        let run = |p: f64| interpolate_filters(from, to, p, &Limits::default());
        let start = "blur(0px) brightness(1) hue-rotate(0deg)";
        check(run(0.0), start);
        check(run(0.25), "blur(1px) brightness(1.25) hue-rotate(22.5deg)");
        check(run(1.0), to);
        check(run(-0.5), "blur(-2px) brightness(0.5) hue-rotate(-45deg)");
        check(run(1.5), "blur(6px) brightness(2.5) hue-rotate(135deg)");
        let bad = interpolate_filters("blur(2px)", "brightness(2)", 0.5, &Limits::default());
        assert_eq!(bad, None);

        let (from, to) = ("0px 0%", "100px 50%");
        let run = |p: f64| interpolate_background(from, to, p, &Limits::default());
        check(run(0.0), from);
        check(run(0.25), "25px 12.5%");
        check(run(1.0), to);
        check(run(-0.5), "-50px -25%");
        check(run(1.5), "150px 75%");
        let padded = interpolate_background("0px 0%, 10px 10%", to, 0.5, &Limits::default());
        check(padded, "50px 25%, 55px 30%");
        let cover = interpolate_background("cover", to, 0.5, &Limits::default());
        assert_eq!(cover, None);

        let (from, to) = ("circle(0px at 0% 0%)", "circle(100px at 50% 50%)");
        let run = |p: f64| interpolate_clip_path(from, to, p, &Limits::default());
        check(run(0.0), from);
        check(run(0.25), "circle(25px at 12.5% 12.5%)");
        check(run(1.0), to);
        check(run(-0.5), "circle(-50px at -25% -25%)");
        check(run(1.5), "circle(150px at 75% 75%)");
        let short = "polygon(0px 0px, 10px 0px)";
        let long = "polygon(0px 0px, 10px 0px, 0px 10px)";
        let bad = interpolate_clip_path(short, long, 0.5, &Limits::default());
        assert_eq!(bad, None);
        let wide = "polygon(0px 0px, 100px 0px)";
        let poly = interpolate_clip_path(short, wide, 0.25, &Limits::default());
        check(poly, "polygon(0px 0px, 32.5px 0px)");
    }

    #[test]
    fn interpolates_inset_and_radial_shapes() {
        let at =
            |from: &str, to: &str, p: f64| interpolate_clip_path(from, to, p, &Limits::default());
        check(
            at("inset(0px)", "inset(10px 20px 30px 40px)", 0.5),
            "inset(5px 10px 15px 20px)",
        );
        check(
            at("inset(0px)", "inset(10px round 5px / 10px)", 0.5),
            "inset(5px round 2.5px / 5px)",
        );
        check(
            at("circle(10px)", "circle(20px at 0% 0%)", 0.5),
            "circle(15px at 25% 25%)",
        );
        check(
            at("ellipse(10px 20px)", "ellipse(30px 40px at 10% 10%)", 0.5),
            "ellipse(20px 30px at 30% 30%)",
        );
        check(
            at(
                "circle(closest-side at 0% 0%)",
                "circle(closest-side at 50% 50%)",
                0.5,
            ),
            "circle(at 25% 25%)",
        );
        assert_eq!(
            at("circle(closest-side)", "circle(farthest-side)", 0.5),
            None
        );
    }
}
