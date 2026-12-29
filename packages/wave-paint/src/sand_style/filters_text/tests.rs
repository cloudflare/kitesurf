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
