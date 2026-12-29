// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Filter, decoration, shadow and misc paint reads from a Sand computed style.

use sand::computed::bg_filters::FilterOp as SandFilterOp;
use sand::computed::{FontStyle as SandFontStyle, LineHeightValue, OverflowMode, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::Document;
use wave_text::fonts::FontStyle;

use super::{current_color, resolve_color, resolve_length};
use crate::backgrounds_text::{TextDecorationSpec, TextShadowSpec};
use crate::{BlendModeKind, FilterOp, Rgba8};

/// Sand blend modes in declaration order; plus-lighter paints as normal.
const BLEND_MODES: [BlendModeKind; 17] = [
    BlendModeKind::Normal,
    BlendModeKind::Multiply,
    BlendModeKind::Screen,
    BlendModeKind::Overlay,
    BlendModeKind::Darken,
    BlendModeKind::Lighten,
    BlendModeKind::Difference,
    BlendModeKind::Exclusion,
    BlendModeKind::ColorDodge,
    BlendModeKind::ColorBurn,
    BlendModeKind::HardLight,
    BlendModeKind::SoftLight,
    BlendModeKind::Hue,
    BlendModeKind::Saturation,
    BlendModeKind::Color,
    BlendModeKind::Luminosity,
    BlendModeKind::Normal,
];

/// Resolve `(weight, style, stretch)` for text painted with `style`.
pub fn text_run_font(pool: &StylePool, style: StyleId) -> (f32, FontStyle, f32) {
    let box_ = pool.get(style);
    let width = match pool.ext_value(box_.ext, PropertyId::FontWidth) {
        Some(ExtValue::Percent(pct)) => *pct,
        _ => 100.0,
    };
    (box_.font_weight, sand_font_style(box_.font_style), width)
}

fn sand_font_style(value: SandFontStyle) -> FontStyle {
    match value.as_str() {
        "normal" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        _ => FontStyle::Oblique(value.degrees()),
    }
}

/// Map a Sand blend mode to the paint blend mode kind.
pub fn blend_mode(pool: &StylePool, style: StyleId) -> BlendModeKind {
    let mode = pool.paint(pool.get(style).paint).mix_blend_mode;
    BLEND_MODES[mode as usize]
}

/// Extract the `filter` list of `style`, lowering `url()` references.
pub fn extract_filters(pool: &StylePool, style: StyleId, doc: &Document) -> Vec<FilterOp> {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    let mut ops = Vec::with_capacity(effects.filters.len());
    for op in &effects.filters {
        push_filter(pool, style, doc, op, &mut ops);
    }
    ops
}

fn push_filter(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    op: &SandFilterOp,
    ops: &mut Vec<FilterOp>,
) {
    use crate::style_extract as se;
    match op {
        SandFilterOp::Blur(v) => ops.push(FilterOp::GaussianBlur(*v)),
        SandFilterOp::Brightness(v) => ops.push(FilterOp::ColorMatrix(se::brightness_matrix(*v))),
        SandFilterOp::Contrast(v) => ops.push(FilterOp::ColorMatrix(se::contrast_matrix(*v))),
        SandFilterOp::Grayscale(v) => ops.push(FilterOp::ColorMatrix(se::grayscale_matrix(*v))),
        SandFilterOp::HueRotate(v) => {
            ops.push(FilterOp::ColorMatrix(se::hue_rotate_matrix(v.to_radians())));
        }
        SandFilterOp::Invert(v) => ops.push(FilterOp::ColorMatrix(se::invert_matrix(*v))),
        SandFilterOp::Opacity(v) => ops.push(FilterOp::ColorMatrix(se::alpha_matrix(*v))),
        SandFilterOp::Saturate(v) => ops.push(FilterOp::ColorMatrix(se::saturate_matrix(*v))),
        SandFilterOp::Sepia(v) => ops.push(FilterOp::ColorMatrix(se::sepia_matrix(*v))),
        SandFilterOp::DropShadow {
            offset_x: dx,
            offset_y: dy,
            blur,
            color,
        } => ops.push(FilterOp::DropShadow {
            dx: *dx,
            dy: *dy,
            blur: *blur,
            color: resolve_color(pool, style, *color),
        }),
        SandFilterOp::Url(url) => push_url_filter(doc, url, ops),
    }
}

/// Extract the `backdrop-filter` list of `style`, lowering `url()` references.
pub fn extract_backdrop_filters(pool: &StylePool, style: StyleId, doc: &Document) -> Vec<FilterOp> {
    let ext = pool.get(style).ext;
    let Some(ExtValue::List { items, .. }) = pool.ext_value(ext, PropertyId::BackdropFilter) else {
        return Vec::new();
    };
    let mut ops = Vec::with_capacity(items.len());
    for item in items.iter() {
        if let ExtValue::Url(url) = item {
            push_url_filter(doc, url, &mut ops);
        } else if let Some(op) = ext_filter_op(item) {
            push_filter(pool, style, doc, &op, &mut ops);
        }
    }
    ops
}

fn ext_filter_op(item: &ExtValue) -> Option<SandFilterOp> {
    let ExtValue::Func { name, args } = item else {
        return None;
    };
    match (*name, args.as_ref()) {
        ("blur", ExtValue::Px(px)) => Some(SandFilterOp::Blur(*px)),
        ("brightness", ExtValue::Number(f)) => Some(SandFilterOp::Brightness(*f)),
        ("contrast", ExtValue::Number(f)) => Some(SandFilterOp::Contrast(*f)),
        ("grayscale", ExtValue::Number(f)) => Some(SandFilterOp::Grayscale(*f)),
        ("hue-rotate", ExtValue::Angle(deg)) => Some(SandFilterOp::HueRotate(*deg)),
        ("invert", ExtValue::Number(f)) => Some(SandFilterOp::Invert(*f)),
        ("opacity", ExtValue::Number(f)) => Some(SandFilterOp::Opacity(*f)),
        ("saturate", ExtValue::Number(f)) => Some(SandFilterOp::Saturate(*f)),
        ("sepia", ExtValue::Number(f)) => Some(SandFilterOp::Sepia(*f)),
        ("drop-shadow", ExtValue::List { items, .. }) => {
            let [ExtValue::Color(color), ExtValue::Px(dx), ExtValue::Px(dy), ExtValue::Px(blur)] =
                items.as_ref()
            else {
                return None;
            };
            Some(SandFilterOp::DropShadow {
                offset_x: *dx,
                offset_y: *dy,
                blur: *blur,
                color: *color,
            })
        }
        _ => None,
    }
}

fn push_url_filter(doc: &Document, url: &str, ops: &mut Vec<FilterOp>) {
    crate::reference_filter::push_url_reference_filter(url, doc, ops);
}

/// Extract a text-decoration spec for one element, if it declares decoration lines.
pub fn extract_text_decoration(
    pool: &StylePool,
    style: StyleId,
    font_size: f32,
) -> Option<TextDecorationSpec> {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    // Sand's underline, overline and line-through bits equal the wave flags.
    let flags = paint.text_decoration_line & 0x07;
    if flags == 0 {
        return None;
    }
    let color = resolve_color(pool, style, paint.text_decoration_color);
    let thickness = match pool.ext_value(box_.ext, PropertyId::TextDecorationThickness) {
        Some(ExtValue::LengthPct(lp)) => resolve_length(pool, *lp, font_size.max(0.0)).max(1.0),
        _ => (font_size * 0.1).max(1.0),
    };
    Some(TextDecorationSpec {
        flags,
        color,
        thickness,
    })
}

/// Extract the computed text-shadow list for one element.
pub fn extract_text_shadows(pool: &StylePool, style: StyleId) -> Vec<TextShadowSpec> {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    effects
        .text_shadows
        .iter()
        .map(|s| TextShadowSpec {
            dx: s.offset_x,
            dy: s.offset_y,
            blur: s.blur,
            color: resolve_color(pool, style, s.color),
        })
        .collect()
}

/// Extract `object-fit` from computed style.
pub fn object_fit(pool: &StylePool, style: StyleId) -> crate::effects_replaced::ObjectFit {
    use crate::effects_replaced::ObjectFit as Fit;
    match pool.ext_value(pool.get(style).ext, PropertyId::ObjectFit) {
        Some(ExtValue::Keyword("none")) => Fit::None,
        Some(ExtValue::Keyword("contain")) => Fit::Contain,
        Some(ExtValue::Keyword("cover")) => Fit::Cover,
        Some(ExtValue::Keyword("scale-down")) => Fit::ScaleDown,
        // "cover scale-down" computes to cover.
        Some(ExtValue::List { .. }) => Fit::Cover,
        _ => Fit::Fill,
    }
}

/// Extract the computed `accent-color` or fall back to a visible accent.
pub fn accent_color(pool: &StylePool, style: StyleId) -> Rgba8 {
    match pool.ext_value(pool.get(style).ext, PropertyId::AccentColor) {
        Some(ExtValue::Color(color)) => resolve_color(pool, style, *color),
        _ => Rgba8::new(0, 95, 204, 255),
    }
}

/// Extract the computed `caret-color`, falling back to `currentColor` for `auto`.
pub fn caret_color(pool: &StylePool, style: StyleId) -> Rgba8 {
    match pool.ext_value(pool.get(style).ext, PropertyId::CaretColor) {
        Some(ExtValue::Color(color)) => resolve_color(pool, style, *color),
        _ => resolve_color(pool, style, current_color(pool, style)),
    }
}

/// Extract computed `(font_size, line_height)` in CSS pixels for form controls.
pub fn form_control_metrics(pool: &StylePool, style: StyleId) -> (f32, f32) {
    let box_ = pool.get(style);
    let raw = box_.used_font_size(pool.effective_zoom(style));
    let font_size = (raw.is_finite() && raw > 0.0)
        .then_some(raw)
        .unwrap_or(16.0);
    let line_height = match box_.line_height {
        LineHeightValue::Normal => font_size * 1.2,
        LineHeightValue::Number(n) => (font_size * n).max(1.0),
        LineHeightValue::Px(px) => px.max(1.0),
    };
    let used = wave_layout::style_extract::used_font_size(font_size);
    (used, line_height)
}

/// Return `(clip_x, clip_y)` indicating whether CSS `overflow` clips each axis.
pub fn overflow_clips_axes(pool: &StylePool, style: StyleId) -> (bool, bool) {
    let box_ = pool.get(style);
    (
        box_.overflow_x != OverflowMode::Visible,
        box_.overflow_y != OverflowMode::Visible,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sand_style::test_support::{stylo, with_sand};
    use crate::style_extract as st;
    use style::properties::ComputedValues;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    macro_rules! same_case {
        ($css:expr, $name:ident) => {
            check($css, $name, st::$name, |a, e| a == e)
        };
    }

    fn check<T: std::fmt::Debug>(
        css: &str,
        sand: impl FnOnce(&StylePool, StyleId) -> T,
        stylo_fn: impl FnOnce(&ComputedValues) -> T,
        eq: impl FnOnce(&T, &T) -> bool,
    ) {
        let (_doc, cv) = stylo(css);
        let expected = stylo_fn(&cv);
        with_sand(css, |pool, style| {
            let actual = sand(pool, style);
            assert!(eq(&actual, &expected), "{css}: {actual:?}");
        });
    }

    fn ops_close(actual: &[FilterOp], expected: &[FilterOp]) -> bool {
        actual.len() == expected.len()
            && actual.iter().zip(expected).all(|(a, e)| match (a, e) {
                (FilterOp::GaussianBlur(a), FilterOp::GaussianBlur(e)) => close(*a, *e),
                (FilterOp::ColorMatrix(a), FilterOp::ColorMatrix(e)) => {
                    a.iter().zip(e).all(|(x, y)| close(*x, *y))
                }
                (
                    FilterOp::DropShadow {
                        dx: ax,
                        dy: ay,
                        blur: ab,
                        color: ac,
                    },
                    FilterOp::DropShadow {
                        dx: ex,
                        dy: ey,
                        blur: eb,
                        color: ec,
                    },
                ) => close(*ax, *ex) && close(*ay, *ey) && close(*ab, *eb) && ac == ec,
                _ => false,
            })
    }

    #[test]
    fn exact_values_match_stylo() {
        for css in ["", "mix-blend-mode: multiply"] {
            same_case!(css, blend_mode);
        }
        for css in ["", "object-fit: cover scale-down"] {
            same_case!(css, object_fit);
        }
        for css in ["", "accent-color: currentcolor; color: red"] {
            same_case!(css, accent_color);
        }
        for css in ["", "color: transparent; caret-color: auto"] {
            same_case!(css, caret_color);
        }
        for css in ["", "overflow-x: clip; overflow-y: visible"] {
            same_case!(css, overflow_clips_axes);
        }
    }

    #[test]
    fn float_values_match_stylo() {
        let font_cases = [
            "",
            "font-weight: 700; font-style: italic; font-stretch: 75%",
            "font-style: oblique 20deg; font-stretch: calc(50% + 50%)",
        ];
        for css in font_cases {
            check(css, text_run_font, st::text_run_font, |a, e| {
                close(a.0, e.0) && close(a.2, e.2) && a.1 == e.1
            });
        }
        let decoration_cases = [
            "",
            "text-decoration-line: underline; text-decoration-thickness: 10%",
            "color: red; text-decoration-line: underline; text-decoration-color: currentcolor",
            "text-decoration-line: underline; text-decoration-thickness: calc(1px + 5%)",
        ];
        for css in decoration_cases {
            check(
                css,
                |pool, style| extract_text_decoration(pool, style, 16.0),
                |cv| st::extract_text_decoration(cv, 16.0),
                |a, e| match (a, e) {
                    (Some(a), Some(e)) => {
                        a.flags == e.flags && a.color == e.color && close(a.thickness, e.thickness)
                    }
                    (None, None) => true,
                    _ => false,
                },
            );
        }
        let shadow_cases = [
            "",
            "text-shadow: 1px 2px 3px currentcolor, 4px 5px 6px red",
            "color: blue; text-shadow: calc(1px + 2px) 3px 4px currentcolor",
        ];
        for css in shadow_cases {
            check(
                css,
                extract_text_shadows,
                st::extract_text_shadows,
                |a, e| {
                    a.len() == e.len()
                        && a.iter().zip(e).all(|(a, e)| {
                            close(a.dx, e.dx)
                                && close(a.dy, e.dy)
                                && close(a.blur, e.blur)
                                && a.color == e.color
                        })
                },
            );
        }
        let filter_cases = [
            "",
            "filter: blur(2px) brightness(50%) hue-rotate(90deg) drop-shadow(1px 2px 3px currentcolor)",
            "filter: blur(calc(1px + 2px))",
            "filter: url(\"data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg'><filter id='b'><feGaussianBlur stdDeviation='4'/></filter></svg>#b\")",
        ];
        for css in filter_cases {
            let (doc, cv) = stylo(css);
            let expected = st::extract_filters(&cv, &doc);
            with_sand(css, |pool, style| {
                let actual = extract_filters(pool, style, &doc);
                assert!(ops_close(&actual, &expected), "{css}: {actual:?}");
            });
        }
        let backdrop_cases = [
            "",
            "backdrop-filter: blur(3px) brightness(50%) drop-shadow(1px 2px 3px currentcolor)",
            "backdrop-filter: blur(calc(1px + 1px))",
            "backdrop-filter: url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'%3E%3Cfilter id='b'%3E%3CfeGaussianBlur stdDeviation='2'/%3E%3C/filter%3E%3C/svg%3E#b\")",
        ];
        for css in backdrop_cases {
            let (doc, cv) = stylo(css);
            let expected = st::extract_backdrop_filters(&cv, &doc);
            with_sand(css, |pool, style| {
                let actual = extract_backdrop_filters(pool, style, &doc);
                assert!(ops_close(&actual, &expected), "{css}: {actual:?}");
            });
        }
        let metrics_cases = [
            "",
            "font-size: 20px; line-height: 1.5",
            "font-size: calc(10px + 10px); line-height: 150%",
            "font-size: 10px; line-height: 0.05",
        ];
        for css in metrics_cases {
            check(
                css,
                form_control_metrics,
                st::form_control_metrics,
                |a, e| close(a.0, e.0) && close(a.1, e.1),
            );
        }
    }
}
