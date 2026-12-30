use super::*;
use crate::backgrounds_text as bt;
use crate::style_extract as st;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;

fn styled(
    html: &str,
    selector: &str,
) -> (
    StylePool,
    StyleId,
    Document,
    NodeId,
    ServoArc<ComputedValues>,
) {
    let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
    let node = doc
        .query_selector(doc.root(), selector)
        .expect("selector")
        .expect("node");
    let cv = doc.computed_style(node).expect("stylo style");
    let style = styles.style_for(node.index() as usize);
    (styles.pool, style, doc, node, cv)
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

#[test]
fn inline_style_reads_match_stylo() {
    let cases = [
        "<div></div>",
        "<div style=\"display: contents\"></div>",
        "<div style=\"display: none\"></div>",
        "<div style=\"display: inline-block\"></div>",
        "<div style=\"display: flex\"></div>",
        "<div style=\"display: inline-flex\"></div>",
        "<div style=\"display: flow-root\"></div>",
        "<div style=\"display: list-item\"></div>",
        "<div style=\"display: inline list-item\"></div>",
        "<div style=\"filter: blur(2px)\"></div>",
        "<div style=\"backdrop-filter: blur(2px)\"></div>",
        "<div style=\"filter: none; backdrop-filter: none\"></div>",
        "<div style=\"opacity: 0.5\"></div>",
        "<div style=\"opacity: 0.5; display: contents\"></div>",
        "<div style=\"mix-blend-mode: multiply\"></div>",
        "<div style=\"isolation: isolate\"></div>",
        "<div style=\"clip-path: circle(50%)\"></div>",
        "<div style=\"outline: 2px solid red\"></div>",
        "<div style=\"outline: 0 solid red\"></div>",
        "<div style=\"outline: 2px hidden red\"></div>",
        "<div style=\"background-image: linear-gradient(red, blue)\"></div>",
        "<div style=\"background-color: red\"></div>",
        "<div style=\"writing-mode: vertical-rl; direction: rtl\"></div>",
        "<div style=\"unicode-bidi: bidi-override; direction: rtl\"></div>",
        "<div style=\"unicode-bidi: bidi-override; direction: ltr\"></div>",
        "<div style=\"-webkit-text-fill-color: red; color: blue\"></div>",
        "<div style=\"text-decoration-line: underline; text-decoration-style: wavy\"></div>",
        "<div style=\"text-shadow: 1px 2px 3px red\"></div>",
    ];
    let rect = crate::rect(10.0, 20.0, 30.0, 40.0);
    let total = PhysicalSize {
        width: 60.0,
        height: 50.0,
    };
    let piece = bt::InlinePiece {
        cut_start: true,
        cut_end: false,
        before: 5.0,
    };
    let border = PhysicalEdges {
        top: 1.0,
        right: 2.0,
        bottom: 3.0,
        left: 4.0,
    };
    for html in cases {
        let (pool, style, doc, node, cv) = styled(html, "div");
        assert_eq!(
            has_effects_filter(&pool, style),
            bt::stylo::has_effects_filter(&cv),
            "{html}"
        );
        assert_eq!(
            box_opacity(&pool, style),
            bt::stylo::box_opacity(&cv),
            "{html}"
        );
        assert_eq!(
            inline_element_has_effects(&pool, style),
            bt::inline_element_has_effects(&cv),
            "{html}"
        );
        assert_eq!(
            is_inline_level_style(&pool, style),
            bt::stylo::is_inline_level_style(&cv),
            "{html}"
        );
        assert_eq!(
            is_item_container(&pool, style),
            bt::stylo::is_item_container(&cv),
            "{html}"
        );
        assert_eq!(
            outline_may_paint(&pool, style),
            bt::stylo::outline_may_paint(&cv),
            "{html}"
        );
        assert_eq!(
            inline_has_background_image(&pool, style),
            bt::stylo::inline_has_background_image(&cv),
            "{html}"
        );
        assert_eq!(
            inline_axis(&pool, style),
            bt::stylo::inline_axis(&cv),
            "{html}"
        );
        assert_eq!(
            generated_text_fill(&pool, style),
            bt::stylo::generated_text_fill(&cv),
            "{html}"
        );
        assert_eq!(
            is_decoration_boundary(&pool, style, &doc, node),
            bt::stylo::is_decoration_boundary(&cv, &doc, node),
            "{html}"
        );
        assert_eq!(
            text_decoration_run(&pool, style, 16.0),
            bt::stylo::text_decoration_run(&cv, 16.0),
            "{html}"
        );
        assert_eq!(
            inline_background_area(&pool, style, rect, 5.0, total),
            bt::stylo::inline_background_area(&cv, rect, 5.0, total),
            "{html}"
        );
        let edges = inline_piece_edges(&pool, style, rect, piece, border);
        let expected_edges = bt::stylo::inline_piece_edges(&cv, rect, piece, border);
        assert_eq!(edges.cut, expected_edges.cut, "{html}");
        assert_eq!(edges.border, expected_edges.border, "{html}");
        assert_eq!(edges.radii, expected_edges.radii, "{html}");
        let mut reach = 0.0_f32;
        for shadow in st::extract_text_shadows(&cv) {
            reach = reach
                .max(shadow.dx.hypot(shadow.dy) + LINE_CULL_SHADOW_REACH * shadow.blur.max(0.0));
        }
        if let Some(spec) = st::extract_text_decoration(&cv, 16.0) {
            reach = reach.max(16.0 + 2.0 * spec.thickness);
        }
        assert!(
            close(text_run_cull_reach(&pool, style, 16.0), reach),
            "{html}"
        );
        let mut reach = 0.0_f32;
        for shadow in st::extract_box_shadows(&cv, rect, [CornerRadius::ZERO; 4]) {
            if !shadow.inset {
                reach = reach.max(
                    shadow.offset_x.hypot(shadow.offset_y)
                        + shadow.spread_radius.max(0.0)
                        + LINE_CULL_SHADOW_REACH * shadow.blur_radius.max(0.0),
                );
            }
        }
        if let Some(outline) = st::extract_outline(&cv) {
            reach = reach.max(outline.width + outline.offset.abs());
        }
        let expected_border = st::computed_border_widths(&cv);
        reach = reach.max(
            expected_border
                .top
                .max(expected_border.right)
                .max(expected_border.bottom)
                .max(expected_border.left),
        );
        assert!(
            close(decoration_cull_reach(&pool, style, rect), reach),
            "{html}"
        );
        let (visible, color, shadows, _) = resolved_run_style(None, &pool, style, &[], false);
        let expected_visible = matches!(
            cv.get_inherited_box().visibility,
            style::values::computed::Visibility::Visible
        );
        assert_eq!(visible, expected_visible, "{html}");
        assert_eq!(
            color,
            st::absolute_to_rgba8(&cv.get_inherited_text().color),
            "{html}"
        );
        assert_eq!(shadows, st::extract_text_shadows(&cv), "{html}");
        let step = resolve_run_step(&pool, style, 16.0, true, &doc, node);
        assert_eq!(step.0, bt::stylo::box_opacity(&cv), "{html}");
        assert_eq!(
            step.1,
            bt::stylo::is_decoration_boundary(&cv, &doc, node),
            "{html}"
        );
        assert_eq!(step.2, bt::stylo::text_decoration_run(&cv, 16.0), "{html}");
    }
}
