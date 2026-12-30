use super::*;
use wave_dom::sand_dom::styled_by_both;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

fn spec_close(a: &EffectLayerSpec, b: &EffectLayerSpec) -> bool {
    a.opacity == b.opacity
        && a.blend_mode == b.blend_mode
        && a.filters == b.filters
        && a.backdrop_filters == b.backdrop_filters
        && a.isolation == b.isolation
        && a.clip_path == b.clip_path
        && a.transform == b.transform
        && a.filter_bounds == b.filter_bounds
        && a.border_rect == b.border_rect
        && a.border_radii
            .iter()
            .zip(&b.border_radii)
            .all(|(x, y)| close(*x, *y))
}

fn with_layout<R>(
    css: &str,
    read: impl FnOnce(&Document, &StylePool, StyleId, LayoutView, Piece) -> R,
) -> R {
    let html = format!("<div style='{css}'></div>");
    let (doc, styles) = styled_by_both(&html);
    let mut text = wave_text::TextContext::new();
    let mut layout = wave_layout::LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let view = layout.view();
    let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
    let piece = view.first_piece(node).unwrap();
    let style = styles.style_for(node.index() as usize);
    read(&doc, &styles.pool, style, view, piece)
}

const CASES: &[&str] = &[
    "opacity: .5",
    "filter: blur(1px)",
    "backdrop-filter: blur(2px)",
    "mix-blend-mode: multiply",
    "clip-path: circle(50%)",
    "isolation: isolate",
    "will-change: opacity",
    "will-change: isolation",
    "opacity: .5; filter: blur(1px)",
    "filter: blur(1px); backdrop-filter: blur(2px)",
];

#[test]
fn effect_spec_matches_stylo() {
    let origin = PhysicalPoint { x: 0.0, y: 0.0 };
    for css in CASES {
        with_layout(css, |doc, pool, style, view, piece| {
            let cv = doc
                .computed_style(doc.query_selector(doc.root(), "div").unwrap().unwrap())
                .unwrap();
            let expected = crate::style_extract::extract_effect_spec(&cv, doc, view, piece, origin);
            let actual = extract_effect_spec(pool, style, doc, view, piece, origin);
            assert!(spec_close(&actual, &expected), "{css}: {actual:?}");
        });
    }
}

#[test]
fn border_rect_effect_spec_matches_stylo() {
    let border_rect = PhysicalRect {
        x: 10.0,
        y: 20.0,
        width: 100.0,
        height: 50.0,
    };
    for css in CASES {
        with_layout(css, |doc, pool, style, _, _| {
            let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
            let cv = doc.computed_style(node).unwrap();
            let expected =
                crate::style_extract::extract_effect_spec_with_border_rect(&cv, doc, border_rect);
            let actual = extract_effect_spec_with_border_rect(pool, style, doc, border_rect);
            assert!(spec_close(&actual, &expected), "{css}: {actual:?}");
        });
    }
}

#[test]
fn inline_effect_spec_matches_stylo() {
    let border_rect = PhysicalRect {
        x: 10.0,
        y: 20.0,
        width: 100.0,
        height: 50.0,
    };
    let cases = [
        "",
        "opacity: .5",
        "filter: blur(1px)",
        "margin: 4px 8px 12px 16px; clip-path: circle(50%)",
        "margin: 10% auto 5% 2%",
        "mix-blend-mode: multiply; will-change: opacity",
        "border: 2px solid red; border-radius: 6px",
    ];
    for css in cases {
        with_layout(css, |doc, pool, style, _, _| {
            let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
            let cv = doc.computed_style(node).unwrap();
            let expected = crate::style_extract::extract_inline_effect_spec(&cv, doc, border_rect);
            let actual = extract_inline_effect_spec(pool, style, doc, border_rect);
            assert!(spec_close(&actual, &expected), "{css}: {actual:?}");
        });
    }
}

#[test]
fn plain_box_has_no_effects() {
    with_layout("", |doc, pool, style, view, piece| {
        let origin = PhysicalPoint { x: 0.0, y: 0.0 };
        let spec = extract_effect_spec(pool, style, doc, view, piece, origin);
        let expected = EffectLayerSpec {
            border_rect: spec.border_rect,
            ..EffectLayerSpec::default()
        };
        assert_eq!(spec, expected);
        assert!(!super::super::stacking::style_has_effects(
            pool, style, false
        ));
    });
}
