use super::*;
use crate::Rgba8;
use style::properties::ComputedValues;
use wave_dom::sand_dom::styled_by_both;

fn with_case<R>(
    html: &str,
    selector: &str,
    read: impl FnOnce(&StylePool, StyleId, &ComputedValues) -> R,
) -> R {
    let (doc, styles) = styled_by_both(html);
    let node = doc.query_selector(doc.root(), selector).unwrap().unwrap();
    let cv = doc.computed_style(node).unwrap();
    let style = styles.style_for(node.index() as usize);
    read(&styles.pool, style, &cv)
}

#[test]
fn style_facts_match_stylo() {
    let cases = [
        ("<div></div>", false, false),
        ("<div style='box-shadow:0 0 2px red'></div>", false, false),
        ("<div style='text-shadow:0 0 2px red'></div>", false, false),
        ("<div style='filter:blur(1px)'></div>", false, false),
        ("<div style='outline:1px solid red'></div>", false, false),
        ("<div style='display:flex'></div>", false, false),
        ("<div style='display:inline-block'></div>", false, false),
        ("<div style='display:inline'></div>", false, false),
        ("<div style='background:red'></div>", false, false),
        ("<div style='border:1px solid'></div>", false, false),
        ("<div style='clip-path:circle(50%)'></div>", false, false),
        (
            "<div style='mask-image:linear-gradient(red,blue)'></div>",
            false,
            false,
        ),
        ("<div style='column-rule:1px solid'></div>", false, false),
        ("<div style='display:table-cell'></div>", false, false),
        ("<div style='display:inline-table'></div>", false, false),
        ("<div style='display:table-row'></div>", false, false),
        ("<div style='display:table-row-group'></div>", false, false),
        ("<div style='display:table-column'></div>", false, false),
        ("<div style='display:table-caption'></div>", false, false),
        ("<div style='overflow:hidden'></div>", false, true),
        ("<div style='overflow:hidden'></div>", false, false),
        (
            "<div style='position:absolute;clip:rect(0,0,0,0)'></div>",
            true,
            false,
        ),
        (
            "<div style='position:relative;clip:rect(0,0,0,0)'></div>",
            true,
            false,
        ),
    ];
    for (html, positioned, clips_overflow) in cases {
        with_case(html, "div", |pool, style, cv| {
            let actual = compute_style_facts(pool, style, positioned, clips_overflow);
            assert_eq!(
                actual,
                crate::stacking::compute_style_facts(cv, positioned, clips_overflow),
                "{html}"
            );
        });
    }
}

#[test]
fn style_has_effects_matches_stylo() {
    let cases = [
        ("<div></div>", false),
        ("<div style='opacity:1'></div>", false),
        ("<div style='opacity:.5'></div>", false),
        ("<div style='mix-blend-mode:multiply'></div>", false),
        ("<div style='filter:blur(1px)'></div>", false),
        ("<div style='backdrop-filter:blur(2px)'></div>", false),
        ("<div style='clip-path:circle(50%)'></div>", false),
        ("<div style='isolation:isolate'></div>", false),
        ("<div style='will-change:opacity'></div>", false),
        ("<div style='will-change:transform'></div>", false),
        ("<div style='will-change:isolation'></div>", false),
        ("<div style='will-change:clip-path'></div>", false),
    ];
    for (html, has_transform) in cases {
        with_case(html, "div", |pool, style, cv| {
            let actual = style_has_effects(pool, style, has_transform);
            assert_eq!(
                actual,
                crate::style_has_effects(cv, has_transform),
                "{html}"
            );
        });
    }
}

#[test]
fn form_control_reads_match_stylo() {
    let cases = [
        ("<input>", "input"),
        ("<input style='appearance:none'>", "input"),
        ("<input style='appearance:base-select'>", "input"),
        ("<div style='color:red'></div>", "div"),
    ];
    for (html, selector) in cases {
        with_case(html, selector, |pool, style, cv| {
            assert_eq!(
                draws_native_box(pool, Some(style)),
                crate::draws_native_box(Some(cv))
            );
            assert_eq!(
                control_text_color(pool, Some(style)),
                crate::control_text_color(Some(cv))
            );
        });
    }
    with_case("<div></div>", "div", |pool, _, _| {
        assert!(!draws_native_box(pool, None));
        assert_eq!(control_text_color(pool, None), Rgba8::BLACK);
    });
}

#[test]
fn effect_scope_guard_checks_style() {
    let (doc, styles) =
        styled_by_both("<div></div><div style='opacity:.5'></div><div style='opacity:0'></div>");
    let mut text = wave_text::TextContext::new();
    let mut layout = wave_layout::LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let view = layout.view();
    let nodes = doc.query_selector_all(doc.root(), "div").unwrap();
    let origin = PhysicalPoint { x: 0.0, y: 0.0 };
    let mut sink = crate::NullSink;
    let mut guard = |node| {
        let piece = view.first_piece(node).unwrap();
        let style = styles.style_for(node.index() as usize);
        push_effect_scope(
            &styles.pool,
            style,
            &doc,
            view,
            piece,
            origin,
            None,
            None,
            &mut sink,
        )
    };
    assert_eq!(guard(nodes[0]), Some(ActiveEffectGuard::default()));
    let faded = guard(nodes[1]).unwrap();
    assert_ne!(faded, ActiveEffectGuard::default());
    assert!(guard(nodes[2]).is_none());
}

#[test]
fn inline_ancestor_effects_match_stylo() {
    let cases = [
        "<div></div>",
        "<div style='opacity:.5'></div>",
        "<div style='opacity:1'></div>",
        "<div style='filter:blur(1px)'></div>",
        "<div style='backdrop-filter:blur(1px)'></div>",
        "<div style='mix-blend-mode:multiply'></div>",
        "<div style='isolation:isolate'></div>",
        "<div style='clip-path:circle(50%)'></div>",
    ];
    for html in cases {
        let (doc, styles) = styled_by_both(html);
        let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
        let expected = doc
            .with_computed_style(node, |cv| {
                cv.get_effects().opacity < 1.0
                    || crate::backgrounds_text::inline_element_has_effects(cv)
            })
            .unwrap_or(false);
        assert_eq!(
            inline_ancestor_has_effects(&styles, node),
            expected,
            "{html}"
        );
    }
}

#[test]
fn clip_path_and_legacy_clip_match_stylo() {
    let clip_cases = [
        "<div style='clip-path:circle(50%)'></div>",
        "<div style='clip-path:none'></div>",
        "<div></div>",
    ];
    for html in clip_cases {
        with_case(html, "div", |pool, style, cv| {
            let expected = !matches!(
                cv.get_svg().clip_path,
                style::values::computed::basic_shape::ClipPath::None
            );
            assert_eq!(has_clip_path(pool, style), expected, "{html}");
        });
    }
    let rect_cases = [
        "clip:rect(10px, 20px, 30px, 40px)",
        "clip:rect(auto, 20px, auto, 40px)",
        "clip:rect(10px, -20px, auto, auto)",
        "clip:auto",
    ];
    for decl in rect_cases {
        let html = format!("<div style='position:absolute;width:50px;height:40px;{decl}'></div>");
        let (doc, styles) = styled_by_both(&html);
        let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
        let cv = doc.computed_style(node).unwrap();
        let style = styles.style_for(node.index() as usize);
        let mut text = wave_text::TextContext::new();
        let mut layout = wave_layout::LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let view = layout.view();
        let piece = view.first_piece(node).unwrap();
        let origin = PhysicalPoint { x: 10.0, y: 20.0 };
        let expected = (|| {
            use style::values::computed::LengthOrAuto;
            use style::values::generics::ClipRectOrAuto;
            let ClipRectOrAuto::Rect(rect) = &cv.get_effects().clip else {
                return None;
            };
            let resolve = |component: &LengthOrAuto, fallback: f32| match component {
                LengthOrAuto::Auto => fallback,
                LengthOrAuto::LengthPercentage(length) => length.px(),
            };
            let wave_layout::view::Rounded(border) = view.border_box(piece)?;
            let (width, height) = (border.width, border.height);
            let left = resolve(&rect.left, 0.0);
            let top = resolve(&rect.top, 0.0);
            let right = resolve(&rect.right, width).max(left);
            let bottom = resolve(&rect.bottom, height).max(top);
            Some(PhysicalRect {
                x: origin.x + left,
                y: origin.y + top,
                width: right - left,
                height: bottom - top,
            })
        })();
        assert_eq!(
            resolve_legacy_clip(&styles.pool, style, view, piece, origin),
            expected,
            "{decl}"
        );
    }
}

#[test]
fn column_box_plain_matches_stylo() {
    let cases = [
        "<div style='display:block'></div>",
        "<div style='display:inline'></div>",
        "<div style='display:table-cell'></div>",
        "<div style='background:red'></div>",
        "<div style='border:1px solid'></div>",
        "<div style='box-shadow:0 0 2px red'></div>",
        "<div style='column-rule:1px solid'></div>",
        "<div style='mask-image:linear-gradient(red,blue)'></div>",
        "<div style='clip-path:circle(50%)'></div>",
        "<div style='border-radius:4px'></div>",
        "<div style='opacity:.5'></div>",
        "<div style='isolation:isolate'></div>",
        "<div style='mix-blend-mode:multiply'></div>",
    ];
    let rect = crate::rect(0.0, 0.0, 100.0, 50.0);
    for html in cases {
        let (doc, styles) = styled_by_both(html);
        let node = doc.query_selector(doc.root(), "div").unwrap().unwrap();
        let cv = doc.computed_style(node).unwrap();
        let style = styles.style_for(node.index() as usize);
        let expected = {
            let border = crate::style_extract::computed_border_widths(&cv);
            let spec = crate::style_extract::extract_effect_spec_with_border_rect(&cv, &doc, rect);
            let bits = crate::stacking::compute_style_facts(&cv, false, false);
            let ok = [
                !crate::style_extract::has_background(&cv) && bits & FACT_REACHES_OUT == 0,
                crate::style_extract::extract_column_rule(&cv).is_none(),
                !crate::border_image::has_border_image_source(&cv)
                    && !crate::effects_replaced::has_mask_image(&cv),
                border.top + border.right + border.bottom + border.left <= 0.0,
                spec.clip_path.is_none() && spec.backdrop_filters.is_empty(),
                spec.opacity >= 1.0,
                spec.blend_mode == crate::BlendModeKind::Normal && !spec.isolation,
                spec.border_radii.iter().all(|r| *r <= 0.0),
                matches!(
                    *cv.get_box().get_display(),
                    style::values::computed::Display::Block
                ),
            ];
            ok.iter().all(|v| *v)
        };
        assert_eq!(
            column_box_is_plain(&styles.pool, style, &doc, rect),
            expected,
            "{html}"
        );
    }
}
