use super::*;
use crate::backgrounds_text as bt;
use crate::style_extract as st;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;

fn styled(
    html: &str,
    selector: &str,
) -> (DocumentStyles, Document, NodeId, ServoArc<ComputedValues>) {
    let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
    let node = doc
        .query_selector(doc.root(), selector)
        .expect("selector")
        .expect("node");
    let cv = doc.computed_style(node).expect("stylo style");
    (styles, doc, node, cv)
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
        "<div style=\"display: inline-grid\"></div>",
        "<div style=\"display: inline-table\"></div>",
        "<div style=\"display: table\"></div>",
        "<div style=\"display: table-cell\"></div>",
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
        let (styles, doc, node, cv) = styled(html, "div");
        let style = styles.style_for(node.index() as usize);
        let pool = &styles.pool;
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
        let ctx = bt::LinePaintContext {
            doc: Some(&doc),
            frag_node: None,
            abs_origin: Default::default(),
            scrolled: Default::default(),
            text_color: Rgba8::BLACK,
            opacity: 1.0,
            decoration: None,
            viewport_clip: crate::rect(-1000.0, -1000.0, 2000.0, 2000.0),
            provider: None,
            fragment_hidden: false,
            inline_piece_totals: Default::default(),
            selection: None,
        };
        let mut cache = bt::line_box::LineCullCache::default();
        let actual = text_run_cull_reach(&ctx, &styles, &doc, Some(node), None, 16.0, &mut cache);
        let expected =
            bt::stylo::compute_run_cull_reach(&ctx, &doc, Some(node), None, 16.0, &mut cache);
        assert_eq!(actual, expected, "{html}");
        let decoration = wave_layout::fragment::LineItem::InlineBoxDecoration {
            node_id: Some(node),
            generated_by: None,
            rect,
            margin_offset_x: 0.0,
            opacity: 1.0,
            cut_start: false,
            cut_end: false,
            before: 0.0,
            stand_in: true,
        };
        let actual = decoration_cull_reach(&ctx, &styles, &doc, &decoration, &mut cache);
        let expected = bt::stylo::decoration_cull_reach(&ctx, &doc, &decoration, &mut cache);
        assert_eq!(actual, expected, "{html}");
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
