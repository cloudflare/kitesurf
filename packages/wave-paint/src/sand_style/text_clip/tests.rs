use super::*;
use crate::backgrounds_text as bt;
use crate::rect;
use crate::Rgba8;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use wave_dom::sand_dom::styled_by_both;
use wave_dom::Document;
use wave_layout::geometry::PhysicalPoint;

fn styled(
    html: &str,
    selector: &str,
) -> (
    Document,
    DocumentStyles,
    StyleId,
    NodeId,
    ServoArc<ComputedValues>,
) {
    let (doc, styles) = styled_by_both(html);
    let node = doc.query_selector(doc.root(), selector).unwrap().unwrap();
    let cv = doc.computed_style(node).unwrap();
    let style = styles.style_for(node.index() as usize);
    (doc, styles, style, node, cv)
}

fn context(doc: Option<&Document>) -> LinePaintContext<'_> {
    LinePaintContext {
        doc,
        frag_node: None,
        abs_origin: PhysicalPoint::default(),
        scrolled: PhysicalPoint::default(),
        text_color: Rgba8([0, 0, 0, 255]),
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(-1000.0, -1000.0, 2000.0, 2000.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: Default::default(),
        selection: None,
    }
}

fn assert_clip(
    actual: Option<TextClipBackground>,
    expected: Option<bt::TextClipBackground>,
    label: &str,
) {
    let actual = actual.map(|clip| (clip.bounds, clip.radii, clip.layers));
    let expected = expected.map(|clip| (clip.bounds, clip.radii, clip.layers));
    assert_eq!(actual, expected, "{label}");
}

#[test]
fn style_reads_and_clip_match_stylo() {
    let cases = [
        "<div></div>",
        "<div style=\"display: contents\"></div>",
        "<div style=\"display: inline; filter: blur(2px)\"></div>",
        "<div style=\"display: inline-block; backdrop-filter: blur(2px)\"></div>",
        "<div style=\"display: flex; filter: blur(2px)\"></div>",
        "<div style=\"unicode-bidi: bidi-override; direction: rtl\"></div>",
        "<div style=\"unicode-bidi: isolate-override; direction: rtl\"></div>",
        "<div style=\"unicode-bidi: bidi-override; direction: ltr\"></div>",
        "<div style=\"border: 2px solid red; border-right: 0\"></div>",
        "<div style=\"background-color: red; background-clip: text\"></div>",
        "<div style=\"background-image: linear-gradient(red, blue); background-clip: text\"></div>",
    ];
    let target = rect(10.0, 20.0, 30.0, 40.0);
    for html in cases {
        let (doc, styles, style, node, cv) = styled(html, "div");
        let pool = &styles.pool;
        let ctx = context(Some(&doc));
        let inline_level =
            cv.get_box().display.is_contents() || bt::stylo::is_inline_level_style(&cv);
        assert_eq!(inline_chain_style(pool, style).0, inline_level, "{html}");
        let mut cache = bt::line_box::LineCullCache::default();
        let filter = bt::stylo::inline_chain_has_filter(&ctx, &doc, node, &mut cache).unwrap();
        assert_eq!(inline_chain_style(pool, style).1, filter, "{html}");
        assert_eq!(
            rtl_override(pool, style),
            bt::stylo::text_run_rtl_override(&ctx, Some(node)),
            "{html}"
        );
        let expected_boxes = bt::TextClipBoxes::of_inline(target, &cv);
        let boxes = text_clip_boxes_of_inline(pool, style, target);
        assert_eq!(boxes.border_rect, expected_boxes.border_rect, "{html}");
        assert_eq!(boxes.border, expected_boxes.border, "{html}");
        assert_eq!(boxes.padding, expected_boxes.padding, "{html}");
        let expected = bt::stylo::text_clip_layers(&ctx, &cv, node, &expected_boxes);
        let actual = text_clip_layers(&ctx, pool, style, node, &boxes);
        assert_clip(actual, expected, html);
    }
}

#[test]
fn text_clip_background_matches_stylo() {
    let cases = [
            "<div style=\"background-image: linear-gradient(red, blue); background-clip: text\">x</div>",
            "<div style=\"background-image: linear-gradient(red, blue)\">x</div>",
        ];
    for (index, html) in cases.into_iter().enumerate() {
        let (doc, styles, style, node, cv) = styled(html, "div");
        let mut text = wave_text::TextContext::new();
        let mut layout = wave_layout::LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let view = LayoutView::for_paint(layout.fragments());
        let piece = view.root_piece().expect("root piece");
        let line = LineBox::default();
        let item = LineItem::TextRun {
            node_id: Some(node),
            generated_by: None,
            font_id: 0,
            font_size_px: 16.0,
            glyph_start: 0,
            glyph_len: 1,
            source_start: 0,
            source_end: 1,
            x: 1.0,
            y: 2.0,
            width: 30.0,
            is_rtl: false,
            is_vertical: false,
        };
        let decorations = FxHashMap::default();
        let ctx = context(Some(&doc));
        let (sand_style, stylo_style) = if index == 0 {
            (None, None)
        } else {
            (Some(style), Some(cv))
        };
        let sand = GeneratedText {
            origin: node,
            style: sand_style,
            is_marker: false,
            is_first_line: false,
            owns_fragment: false,
        };
        let stylo = bt::stylo::GeneratedText {
            origin: node,
            style: stylo_style,
            is_marker: false,
            is_first_line: false,
            owns_fragment: false,
        };
        let expected = bt::stylo::text_clip_background(
            &ctx,
            view,
            piece,
            None,
            &decorations,
            &line,
            &item,
            Some(&stylo),
        );
        let actual = text_clip_background(
            &ctx,
            &styles,
            view,
            piece,
            None,
            &decorations,
            &line,
            &item,
            Some(&sand),
        );
        assert_clip(actual, expected, html);
    }
}
