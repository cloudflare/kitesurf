use super::*;
use crate::backgrounds_text::BackgroundLayer;
use crate::borders_shadows::CornerRadius;
use crate::ClipShape;
use wave_dom::{Document, NodeId};

fn style_of(css: &str) -> (Document, NodeId) {
    let html = format!(
            "<!doctype html><html><head><style>#t{{{css}}}</style></head><body><div id='t'></div></body></html>"
        );
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let node = doc
        .query_selector(doc.root(), "#t")
        .expect("selector")
        .expect("node");
    (doc, node)
}

#[test]
fn a_color_channel_rounds_as_f32_round_does() {
    let below_half = f32::from_bits(0.5f32.to_bits() - 1) / 255.0;
    let steps = (0..=65_536u32).map(|step| step as f32 / 65_536.0);
    let halves = (0..255u32).map(|whole| (whole as f32 + 0.5) / 255.0);
    let odd = [below_half, -0.0, -1.0, 2.0, f32::NAN, f32::INFINITY];
    for value in steps.chain(halves).chain(odd) {
        let expected = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        assert_eq!(channel_to_u8(value), expected, "{value}");
    }
}

fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "expected {expected}, got {actual}"
    );
}

fn layers_for(css: &str, rect: PhysicalRect) -> Vec<BackgroundLayer> {
    let (doc, node) = style_of(css);
    doc.with_computed_style(node, |cv| {
        let radii = border_radii(cv, rect);
        let border = computed_border_widths(cv);
        let padding = PhysicalEdges::default();
        extract_background_layers(
            cv,
            Some(node),
            rect,
            rect,
            rect,
            radii,
            border,
            padding,
            None,
        )
    })
    .expect("computed style")
}

#[test]
fn background_position_percentages_use_free_space_basis() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let layers = layers_for(
        "background-image: linear-gradient(red, blue); background-size: 20px 20px; \
             background-position: 50% 50%; background-repeat: no-repeat",
        rect,
    );
    let BackgroundLayer::LinearGradient {
        rect: layer_rect, ..
    } = &layers[0]
    else {
        panic!("expected linear gradient");
    };
    assert_close(layer_rect.x, 40.0);
    assert_close(layer_rect.y, 40.0);
    assert_close(layer_rect.width, 20.0);
    assert_close(layer_rect.height, 20.0);
}

#[test]
fn corner_linear_gradient_angles_use_css_perpendicular_direction() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
    };
    let expected = 100.0_f32.atan2(200.0).to_degrees();
    let cases = [
        ("to top right", expected),
        ("to bottom right", 180.0 - expected),
        ("to bottom left", 180.0 + expected),
        ("to top left", 360.0 - expected),
    ];
    for (direction, angle) in cases {
        let css = format!("background-image: linear-gradient({direction}, red, blue)");
        let layers = layers_for(&css, rect);
        let BackgroundLayer::LinearGradient { angle_deg, .. } = &layers[0] else {
            panic!("expected linear gradient for {direction}");
        };
        assert_close(*angle_deg, angle);
    }
}

#[test]
fn repeating_gradients_and_background_repeat_flags_are_extracted() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let layers = layers_for(
        "background-image: repeating-linear-gradient(red 0px, blue 20px); \
             background-size: 20px 20px; background-repeat: no-repeat",
        rect,
    );
    let BackgroundLayer::LinearGradient {
        repeating, repeat, ..
    } = &layers[0]
    else {
        panic!("expected linear gradient");
    };
    assert!(*repeating);
    assert_eq!(*repeat, [false, false]);
    let plain = layers_for("background-image: linear-gradient(red, blue)", rect);
    let BackgroundLayer::LinearGradient {
        repeating, repeat, ..
    } = &plain[0]
    else {
        panic!("expected linear gradient");
    };
    assert!(!*repeating);
    assert_eq!(*repeat, [true, true]);
    let radial = layers_for(
        "background-image: repeating-radial-gradient(red 0px, blue 20px)",
        rect,
    );
    let BackgroundLayer::RadialGradient { repeating, .. } = &radial[0] else {
        panic!("expected radial gradient");
    };
    assert!(*repeating);
    let conic = layers_for(
        "background-image: repeating-conic-gradient(red 0deg, blue 90deg)",
        rect,
    );
    let BackgroundLayer::ConicGradient { repeating, .. } = &conic[0] else {
        panic!("expected conic gradient");
    };
    assert!(*repeating);
}

#[test]
fn elliptical_radial_gradient_extents_and_stop_ray() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
    };
    let radii_of = |css: &str| -> [f32; 2] {
        let layers = layers_for(css, rect);
        let BackgroundLayer::RadialGradient { radii, .. } = &layers[0] else {
            panic!("expected radial gradient");
        };
        *radii
    };
    let sqrt2 = std::f32::consts::SQRT_2;
    let cases: [(&str, [f32; 2]); 8] = [
        ("ellipse farthest-side at 25% 50%", [150.0, 50.0]),
        ("ellipse closest-side at 25% 50%", [50.0, 50.0]),
        (
            "ellipse farthest-corner at 25% 50%",
            [150.0 * sqrt2, 50.0 * sqrt2],
        ),
        (
            "ellipse closest-corner at 25% 50%",
            [50.0 * sqrt2, 50.0 * sqrt2],
        ),
        ("circle farthest-side at 25% 50%", [150.0, 150.0]),
        ("circle closest-side at 25% 50%", [50.0, 50.0]),
        (
            "circle farthest-corner at 25% 50%",
            [150.0_f32.hypot(50.0); 2],
        ),
        (
            "circle closest-corner at 25% 50%",
            [50.0_f32.hypot(50.0); 2],
        ),
    ];
    for (shape, expected) in cases {
        let css = format!("background-image: radial-gradient({shape}, red, blue)");
        let radii = radii_of(&css);
        assert_close(radii[0], expected[0]);
        assert_close(radii[1], expected[1]);
    }
    let layers = layers_for(
        "background-image: radial-gradient(ellipse 50px 100px at center, red 25px, blue 50px)",
        rect,
    );
    let BackgroundLayer::RadialGradient { stops, .. } = &layers[0] else {
        panic!("expected radial gradient");
    };
    assert_eq!(stops.len(), 2);
    assert_close(stops[0].offset, 0.5);
    assert_close(stops[1].offset, 1.0);
}

#[test]
fn solid_background_clip_uses_rounded_padding_and_content_clips() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let (doc, node) = style_of(
        "background: red; border: 10px solid transparent; border-radius: 20px; \
             background-clip: padding-box",
    );
    let layers = doc
        .with_computed_style(node, |cv| {
            let radii = border_radii(cv, rect);
            let border = computed_border_widths(cv);
            let padding_rect = PhysicalRect {
                x: 10.0,
                y: 10.0,
                width: 80.0,
                height: 80.0,
            };
            extract_background_layers(
                cv,
                Some(node),
                rect,
                padding_rect,
                padding_rect,
                radii,
                border,
                PhysicalEdges::default(),
                None,
            )
        })
        .expect("computed style");
    let BackgroundLayer::Solid {
        clip:
            Some(ClipShape::RoundedRect {
                rect: clip_rect,
                radii,
            }),
        ..
    } = &layers[0]
    else {
        panic!("expected rounded padding clip, got {:?}", layers[0]);
    };
    assert_close(clip_rect.x, 10.0);
    assert_close(clip_rect.width, 80.0);
    assert!(radii.iter().all(|r| (*r - 10.0).abs() < 1e-3));

    let (doc, node) = style_of(
        "background: red; border: 10px solid transparent; padding: 5px; \
             border-radius: 20px; background-clip: content-box",
    );
    let layers = doc
        .with_computed_style(node, |cv| {
            let radii = border_radii(cv, rect);
            let border = computed_border_widths(cv);
            let padding_edges = PhysicalEdges {
                top: 5.0,
                right: 5.0,
                bottom: 5.0,
                left: 5.0,
            };
            let content_rect = PhysicalRect {
                x: 15.0,
                y: 15.0,
                width: 70.0,
                height: 70.0,
            };
            extract_background_layers(
                cv,
                Some(node),
                rect,
                content_rect,
                content_rect,
                radii,
                border,
                padding_edges,
                None,
            )
        })
        .expect("computed style");
    let BackgroundLayer::Solid {
        clip:
            Some(ClipShape::RoundedRect {
                rect: clip_rect,
                radii,
            }),
        ..
    } = &layers[0]
    else {
        panic!("expected rounded content clip, got {:?}", layers[0]);
    };
    assert_close(clip_rect.x, 15.0);
    assert_close(clip_rect.width, 70.0);
    assert!(radii.iter().all(|r| (*r - 5.0).abs() < 1e-3));
}

#[test]
fn padding_clip_elliptical_radii_preserve_both_axes() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let (doc, node) = style_of("border-radius: 20px / 10px; border: 2px solid black");
    let (elliptical, circular) = doc
        .with_computed_style(node, |cv| {
            (
                padding_clip_elliptical_radii(cv, rect),
                padding_clip_radii(cv, rect),
            )
        })
        .expect("computed style");
    assert_eq!(elliptical, [CornerRadius::new(18.0, 8.0); 4]);
    assert!(circular.iter().all(|r| (*r - 18.0).abs() < 1e-3));
}

#[test]
fn blend_mode_maps_all_eight_extended_values() {
    let cases = [
        ("color-dodge", crate::BlendModeKind::ColorDodge),
        ("color-burn", crate::BlendModeKind::ColorBurn),
        ("hard-light", crate::BlendModeKind::HardLight),
        ("soft-light", crate::BlendModeKind::SoftLight),
        ("hue", crate::BlendModeKind::Hue),
        ("saturation", crate::BlendModeKind::Saturation),
        ("color", crate::BlendModeKind::Color),
        ("luminosity", crate::BlendModeKind::Luminosity),
    ];
    for (keyword, expected) in cases {
        let (doc, node) = style_of(&format!("mix-blend-mode: {keyword}"));
        let mode = doc
            .with_computed_style(node, blend_mode)
            .expect("computed style");
        assert_eq!(mode, expected, "{keyword}");
    }
}

#[test]
fn object_position_and_background_attachment_are_extracted() {
    let (doc, node) = style_of("object-position: 25% 75%; background-attachment: fixed");
    let (position, fixed) = doc
        .with_computed_style(node, |cv| {
            (
                extract_object_position(cv),
                background_attachment_fixed(cv, 0),
            )
        })
        .expect("computed style");
    assert_close(position[0].resolve(Length::new(100.0)).px(), 25.0);
    assert_close(position[1].resolve(Length::new(100.0)).px(), 75.0);
    assert!(fixed);
    let (doc, node) = style_of("background-attachment: scroll");
    let fixed = doc
        .with_computed_style(node, |cv| background_attachment_fixed(cv, 0))
        .expect("computed style");
    assert!(!fixed);
    let (doc, node) = style_of(
        "background-image: linear-gradient(red, blue), linear-gradient(blue, red); \
             background-attachment: fixed, scroll",
    );
    let flags = doc
        .with_computed_style(node, |cv| {
            (
                background_attachment_fixed(cv, 0),
                background_attachment_fixed(cv, 1),
            )
        })
        .expect("computed style");
    assert_eq!(flags, (true, false));
}

#[test]
fn normalize_stops_preserves_out_of_range_offsets_and_keeps_all() {
    let red = Rgba8::new(255, 0, 0, 255);
    let blue = Rgba8::new(0, 0, 255, 255);
    let stops = normalize_stops(vec![(Some(0.0), red), (Some(2.0), blue)]);
    assert_eq!(stops.len(), 2);
    assert_close(stops[0].offset, 0.0);
    assert_close(stops[1].offset, 2.0);
    let negative = normalize_stops(vec![(Some(-0.5), red), (Some(0.5), blue)]);
    assert_close(negative[0].offset, -0.5);
    assert_close(negative[1].offset, 0.5);
    let many: Vec<(Option<f32>, Rgba8)> = (0..300)
        .map(|index| (Some(index as f32 / 300.0), red))
        .collect();
    assert_eq!(normalize_stops(many).len(), 300);
}

#[test]
fn computed_border_widths_zero_none_and_hidden_sides() {
    let (doc, node) = style_of("border-width: 5px; border-style: solid none hidden dashed");
    let widths = doc
        .with_computed_style(node, computed_border_widths)
        .expect("computed style");
    assert_close(widths.top, 5.0);
    assert_close(widths.right, 0.0);
    assert_close(widths.bottom, 0.0);
    assert_close(widths.left, 5.0);
}

#[test]
fn clip_path_boxes_use_inset_rounded_radii() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let padding_rect = PhysicalRect {
        x: 2.0,
        y: 2.0,
        width: 96.0,
        height: 96.0,
    };
    let content_rect = PhysicalRect {
        x: 5.0,
        y: 5.0,
        width: 90.0,
        height: 90.0,
    };
    let margin_rect = PhysicalRect {
        x: -2.0,
        y: -2.0,
        width: 104.0,
        height: 104.0,
    };
    let border = PhysicalEdges {
        top: 2.0,
        right: 2.0,
        bottom: 2.0,
        left: 2.0,
    };
    let padding = PhysicalEdges {
        top: 3.0,
        right: 3.0,
        bottom: 3.0,
        left: 3.0,
    };
    let cases = [
        ("border-box", rect, 20.0, 10.0),
        ("padding-box", padding_rect, 18.0, 8.0),
        ("content-box", content_rect, 15.0, 5.0),
    ];
    for (keyword, expected_rect, expected_rx, expected_ry) in cases {
        let (doc, node) = style_of(&format!(
            "clip-path: {keyword}; border-radius: 20px / 10px; \
                 border: 2px solid black; padding: 3px"
        ));
        let clip = doc
            .with_computed_style(node, |cv| {
                let radii = border_radii(cv, rect);
                extract_clip_path(
                    cv,
                    rect,
                    padding_rect,
                    content_rect,
                    margin_rect,
                    radii,
                    border,
                    padding,
                )
            })
            .expect("computed style")
            .expect("clip path");
        match clip {
            ClipShape::RoundedRectElliptical { rect: got, radii } => {
                assert_close(got.x, expected_rect.x);
                assert_close(got.y, expected_rect.y);
                assert_close(got.width, expected_rect.width);
                assert_close(got.height, expected_rect.height);
                assert_close(radii[0].rx, expected_rx);
                assert_close(radii[0].ry, expected_ry);
            }
            other => panic!("expected rounded clip for {keyword}, got {other:?}"),
        }
    }
}

fn effect_spec_for(css: &str) -> EffectLayerSpec {
    let html = format!(
        "<!doctype html><html><head><style>#t{{{css}}}</style></head>\
             <body><div id='t'></div></body></html>"
    );
    effect_spec_in(&html)
}

fn effect_spec_in(html: &str) -> EffectLayerSpec {
    use wave_layout::geometry::PhysicalPoint;
    use wave_layout::LayoutEngine;
    use wave_text::TextContext;
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let node = doc
        .query_selector(doc.root(), "#t")
        .expect("selector")
        .expect("node");
    let view = layout.view();
    let piece = view.first_piece(node).expect("fragment");
    let origin = PhysicalPoint { x: 0.0, y: 0.0 };
    doc.with_computed_style(node, |cv| {
        extract_effect_spec(cv, &doc, view, piece, origin)
    })
    .expect("computed style")
}

#[test]
fn effect_spec_extracts_isolation() {
    assert!(effect_spec_for("isolation: isolate; width: 10px; height: 10px").isolation);
    assert!(!effect_spec_for("isolation: auto; width: 10px; height: 10px").isolation);
}

#[test]
fn effect_spec_lowers_document_filter_references() {
    let spec = effect_spec_in(
        "<!doctype html><svg><filter id='blur'><feGaussianBlur stddeviation='3'/></filter>\
             <filter id='alpha'><feGaussianBlur in='SourceAlpha' stdDeviation='3'/></filter>\
             </svg><div id='t' style='filter: url(#blur) url(#alpha) url(#none) invert(1)'></div>",
    );
    assert_eq!(spec.filters.len(), 2, "{:?}", spec.filters);
    assert_eq!(spec.filters[0], FilterOp::GaussianBlur(3.0));
    assert!(matches!(spec.filters[1], FilterOp::ColorMatrix(_)));
}

#[test]
fn effect_spec_lowers_svg_data_url_filter_references() {
    let spec = effect_spec_for(
        "filter: url(\"data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg'>\
             <filter id='b'><feGaussianBlur stdDeviation='4' /></filter></svg>#b\")",
    );
    assert_eq!(spec.filters, vec![FilterOp::GaussianBlur(4.0)]);
    let backdrop = effect_spec_for(
        "backdrop-filter: url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'%3E\
             %3Cfilter id='b'%3E%3CfeGaussianBlur stdDeviation='2'/%3E%3C/filter%3E%3C/svg%3E#b\")",
    );
    assert_eq!(backdrop.backdrop_filters, vec![FilterOp::GaussianBlur(2.0)]);
}

#[test]
fn gradient_background_size_auto_uses_origin_rect_dimension() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 80.0,
    };
    let layers = layers_for(
        "background-image: linear-gradient(red, blue); \
             background-size: 20px auto; background-repeat: no-repeat",
        rect,
    );
    let BackgroundLayer::LinearGradient {
        rect: layer_rect, ..
    } = &layers[0]
    else {
        panic!("expected linear gradient");
    };
    assert_close(layer_rect.width, 20.0);
    assert_close(layer_rect.height, 80.0);
    let layers = layers_for(
        "background-image: linear-gradient(red, blue); \
             background-size: auto 30px; background-repeat: no-repeat",
        rect,
    );
    let BackgroundLayer::LinearGradient {
        rect: layer_rect, ..
    } = &layers[0]
    else {
        panic!("expected linear gradient");
    };
    assert_close(layer_rect.width, 100.0);
    assert_close(layer_rect.height, 30.0);
}

#[test]
fn fixed_attachment_layer_sizes_against_viewport() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let viewport = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 200.0,
    };
    let (doc, node) = style_of(
        "background-image: linear-gradient(red, blue), linear-gradient(blue, red); \
             background-attachment: fixed, scroll; background-repeat: no-repeat",
    );
    let layers = doc
        .with_computed_style(node, |cv| {
            let radii = border_radii(cv, rect);
            let border = computed_border_widths(cv);
            extract_background_layers_with_viewport(
                cv,
                Some(node),
                rect,
                rect,
                rect,
                radii,
                border,
                PhysicalEdges::default(),
                None,
                Some(viewport),
            )
        })
        .expect("computed style");
    assert_eq!(layers.len(), 2);
    let BackgroundLayer::LinearGradient {
        rect: scroll_rect, ..
    } = &layers[0]
    else {
        panic!("expected scroll linear gradient");
    };
    assert_close(scroll_rect.width, 100.0);
    assert_close(scroll_rect.height, 100.0);
    let BackgroundLayer::LinearGradient {
        rect: fixed_rect, ..
    } = &layers[1]
    else {
        panic!("expected fixed linear gradient");
    };
    assert_close(fixed_rect.width, 300.0);
    assert_close(fixed_rect.height, 200.0);
}

#[test]
fn extract_box_shadows_carries_elliptical_radii_pairs() {
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let (doc, node) = style_of("border-radius: 10px / 5px; box-shadow: 2px 3px 4px black");
    let shadows = doc
        .with_computed_style(node, |cv| {
            let radii = border_radii(cv, rect);
            extract_box_shadows(cv, rect, radii)
        })
        .expect("computed style");
    assert_eq!(shadows.len(), 1);
    assert_eq!(
        shadows[0].radii_xy,
        Some([10.0, 5.0, 10.0, 5.0, 10.0, 5.0, 10.0, 5.0])
    );
    assert!(shadows[0].radii.iter().all(|r| (*r - 10.0).abs() < 1e-3));
}

#[test]
fn calc_background_size_clamped_to_zero_omits_layer() {
    struct SingleBgProvider(f32, f32);
    impl PaintResourceProvider for SingleBgProvider {
        fn background_image(&self, _node: NodeId, _url: &str) -> Option<(u64, f32, f32)> {
            Some((42, self.0, self.1))
        }
    }
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 50.0,
    };
    let (doc, node) = style_of(
        "background-image: url(a.png); background-repeat: no-repeat; \
             background-size: calc(50px + 50%) calc(10px - 50%)",
    );
    let provider = SingleBgProvider(32.0, 32.0);
    let layers = doc
        .with_computed_style(node, |cv| {
            extract_background_layers(
                cv,
                Some(node),
                rect,
                rect,
                rect,
                [CornerRadius::ZERO; 4],
                PhysicalEdges::default(),
                PhysicalEdges::default(),
                Some(&provider),
            )
        })
        .expect("computed style");
    assert!(layers.is_empty(), "zero-height calc() omits background");
}

#[test]
fn intrinsic_size_one_sided_and_cover_contain_match_css_backgrounds() {
    let area = [80.0, 100.0];
    let only_w = IntrinsicSize::from_provider(60.0, 0.0);
    assert_eq!(only_w.auto(area), [60.0, 100.0]);
    assert_eq!(only_w.cover_or_contain(area, false), [80.0, 100.0]);
    assert_eq!(only_w.cover_or_contain(area, true), [80.0, 100.0]);
    assert_close(only_w.explicit_auto_axis(50.0, false, area), 60.0);
    assert_close(only_w.explicit_auto_axis(50.0, true, area), 100.0);

    let only_h = IntrinsicSize::from_provider(0.0, 60.0);
    assert_eq!(only_h.auto(area), [80.0, 60.0]);
    assert_eq!(only_h.cover_or_contain(area, false), [80.0, 100.0]);
    assert_eq!(only_h.cover_or_contain(area, true), [80.0, 100.0]);
    assert_close(only_h.explicit_auto_axis(50.0, true, area), 60.0);
    assert_close(only_h.explicit_auto_axis(50.0, false, area), 80.0);

    let ratio = IntrinsicSize::from_provider(-(4.0 / 6.0), 0.0);
    let contain = ratio.cover_or_contain(area, false);
    assert_close(contain[0], 200.0 / 3.0);
    assert_close(contain[1], 100.0);
    let cover = ratio.cover_or_contain(area, true);
    assert_close(cover[0], 80.0);
    assert_close(cover[1], 120.0);
}

#[test]
fn caret_color_and_form_metrics_extract_computed_values() {
    let (doc, node) =
        style_of("color: transparent; caret-color: rgb(255, 0, 0); font: 16px/24px monospace");
    let (caret, metrics) = doc
        .with_computed_style(node, |cv| (caret_color(cv), form_control_metrics(cv)))
        .expect("computed style");
    assert_eq!(caret, Rgba8::new(255, 0, 0, 255));
    assert_close(metrics.0, 16.0);
    assert_close(metrics.1, 24.0);
}

#[test]
fn background_image_layers_keep_every_entry() {
    let cap = 160;
    let gradients: Vec<String> = (0..cap)
        .map(|index| format!("linear-gradient({index}deg, red, blue)"))
        .collect();
    let css = format!("background-image: {};", gradients.join(", "));
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let layers = layers_for(&css, rect);
    assert_eq!(layers.len(), cap);
    let BackgroundLayer::LinearGradient { angle_deg, .. } = &layers[cap - 1] else {
        panic!("expected linear gradient");
    };
    assert_close(*angle_deg, 0.0);
    let BackgroundLayer::LinearGradient { angle_deg, .. } = &layers[0] else {
        panic!("expected linear gradient");
    };
    assert_close(*angle_deg, (cap - 1) as f32);
}

#[test]
fn degenerate_basic_shapes_clip_to_an_empty_rect() {
    let rect = PhysicalRect {
        x: 1.0,
        y: 2.0,
        width: 100.0,
        height: 100.0,
    };
    for css in [
        "circle(0px)",
        "ellipse(0px 10px)",
        "polygon(0 0, 10px 10px)",
    ] {
        let (doc, node) = style_of(&format!("clip-path: {css}"));
        let clip = doc
            .with_computed_style(node, |cv| {
                let radii = border_radii(cv, rect);
                let border = computed_border_widths(cv);
                let padding = PhysicalEdges::default();
                extract_clip_path(cv, rect, rect, rect, rect, radii, border, padding)
            })
            .expect("computed style")
            .expect("clip path");
        match clip {
            ClipShape::Rect(got) => {
                assert_eq!(got.width, 0.0, "{css}");
                assert_eq!(got.height, 0.0, "{css}");
                assert_eq!((got.x, got.y), (rect.x, rect.y), "{css}");
            }
            other => panic!("expected empty rect clip for {css}, got {other:?}"),
        }
    }
    let (doc, node) = style_of("clip-path: none");
    let clip = doc.with_computed_style(node, |cv| {
        let radii = border_radii(cv, rect);
        let border = computed_border_widths(cv);
        let padding = PhysicalEdges::default();
        extract_clip_path(cv, rect, rect, rect, rect, radii, border, padding)
    });
    assert!(clip.expect("computed style").is_none());
}
