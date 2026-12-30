use super::*;
use crate::backgrounds_text::LinePaintContext;
use crate::borders_shadows::{
    paint_borders, paint_box_shadows, shadow_radii, CornerRadius, OutsetShadowClip,
};
use crate::style_extract as st;
use crate::Rgba8;
use sand::selectors::PseudoElement;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use style::values::computed::{Length, Margin};
use wave_dom::Document;
use wave_layout::fragment::{FragmentInit, FragmentTree};
use wave_layout::geometry::PhysicalPoint;
use wave_layout::view::LayoutView;

#[derive(Default)]
struct Sink {
    fills: Vec<(PhysicalRect, Rgba8)>,
    opacities: Vec<f32>,
    clips: Vec<ClipShape>,
    shadows: Vec<crate::BoxShadowParams>,
    parts: Vec<PaintPartKind>,
    events: Vec<&'static str>,
}

impl PaintSink for Sink {
    fn push_transform(&mut self, _: [f64; 6]) {}
    fn pop_transform(&mut self) {}
    fn push_clip(&mut self, clip: ClipShape) {
        self.clips.push(clip);
    }
    fn pop_clip(&mut self) {}
    fn push_opacity(&mut self, alpha: f32) {
        self.opacities.push(alpha);
        self.events.push("opacity");
    }
    fn pop_opacity(&mut self) {
        self.events.push("/opacity");
    }
    fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8) {
        self.fills.push((rect, color));
    }
    fn draw_box_shadow(&mut self, shadow: crate::BoxShadowParams) {
        self.shadows.push(shadow);
    }
    fn begin_part(&mut self, _: NodeId, part: PaintPartKind) {
        self.parts.push(part);
    }
    fn end_part(&mut self) {}
    fn begin_pseudo(&mut self, _: NodeId, _: Option<crate::effects_replaced::MaskSpec>) {
        self.events.push("pseudo");
    }
    fn end_pseudo(&mut self) {
        self.events.push("/pseudo");
    }
}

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

fn empty_tree() -> FragmentTree {
    let mut tree = FragmentTree::new();
    let box_id = BoxId::from_index(0).expect("box id");
    tree.alloc_fragment(FragmentInit::new(box_id, None, PhysicalRect::default()));
    tree
}

fn context<'a>(doc: Option<&'a Document>) -> LinePaintContext<'a> {
    LinePaintContext {
        doc,
        frag_node: None,
        abs_origin: PhysicalPoint::default(),
        scrolled: PhysicalPoint::default(),
        text_color: Rgba8::new(1, 2, 3, 255),
        opacity: 1.0,
        decoration: None,
        viewport_clip: crate::rect(0.0, 0.0, 100.0, 100.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: Default::default(),
        selection: None,
    }
}

fn stylo_margin(cv: &ComputedValues, basis: f32) -> PhysicalEdges {
    let margin = cv.get_margin();
    let resolve = |value: &Margin| match value {
        Margin::LengthPercentage(lp) => lp.resolve(Length::new(basis.max(0.0))).px().max(0.0),
        _ => 0.0,
    };
    PhysicalEdges {
        top: resolve(&margin.margin_top),
        right: resolve(&margin.margin_right),
        bottom: resolve(&margin.margin_bottom),
        left: resolve(&margin.margin_left),
    }
}

#[test]
fn margin_edges_match_stylo() {
    let cases = [
        "<div></div>",
        "<div style=\"margin: 4px 8px 12px 16px\"></div>",
        "<div style=\"margin: auto\"></div>",
        "<div style=\"margin: 10% 5% -3px auto\"></div>",
        "<div style=\"margin-left: calc(10% + 4px); margin-top: -2px\"></div>",
    ];
    for html in cases {
        let (pool, style, _, _, cv) = styled(html, "div");
        for basis in [0.0, 40.0, 200.0] {
            assert_eq!(
                computed_margin_edges(&pool, style, basis),
                stylo_margin(&cv, basis),
                "{html} basis {basis}"
            );
        }
    }
}

#[test]
fn inset_shadows_match_stylo() {
    let target = crate::rect(10.0, 20.0, 60.0, 40.0);
    let edges = bt::InlinePieceEdges {
        cut: PhysicalEdges::default(),
        border: PhysicalEdges {
            top: 2.0,
            right: 3.0,
            bottom: 4.0,
            left: 5.0,
        },
        radii: [
            CornerRadius::new(6.0, 6.0),
            CornerRadius::new(0.0, 0.0),
            CornerRadius::new(6.0, 6.0),
            CornerRadius::new(0.0, 0.0),
        ],
    };
    let cases = [
        "<div></div>",
        "<div style=\"box-shadow: inset 1px 2px 3px red\"></div>",
        "<div style=\"box-shadow: inset 2px 3px red, inset 0 0 4px blue\"></div>",
        "<div style=\"box-shadow: inset 1px 2px 3px red; border-radius: 6px\"></div>",
    ];
    for html in cases {
        let (pool, style, _, _, cv) = styled(html, "div");
        let mut sink = Sink::default();
        paint_inline_inset_shadows(&mut sink, &pool, style, target, &edges, &{
            let radii = st::border_radii(&cv, target);
            st::extract_box_shadows(&cv, target, radii)
        });
        let mut expected = Sink::default();
        let radii = st::border_radii(&cv, target);
        let shadows = st::extract_box_shadows(&cv, target, radii);
        if shadows.iter().any(|shadow| shadow.inset) {
            let border = edges.border;
            let padding = PhysicalRect {
                x: target.x + border.left,
                y: target.y + border.top,
                width: (target.width - border.left - border.right).max(0.0),
                height: (target.height - border.top - border.bottom).max(0.0),
            };
            let padding_radii =
                crate::radii::padding_clip_elliptical_radii_from(edges.radii, border);
            paint_box_shadows(
                &mut expected,
                padding,
                shadow_radii(padding_radii),
                st::border_corner_shapes(&cv),
                &shadows,
                Some(true),
                Some(crate::elliptical_radii_xy(padding_radii)),
                OutsetShadowClip::ToBorderShape,
            );
        }
        assert_eq!(sink.shadows, expected.shadows, "{html}");
        assert_eq!(sink.fills, expected.fills, "{html}");
    }
}

#[test]
fn inline_box_paint_matches_stylo_values() {
    let target = crate::rect(10.0, 20.0, 60.0, 40.0);
    let piece = bt::InlinePiece {
        cut_start: true,
        cut_end: false,
        before: 0.0,
    };
    let cases = [
        "<div style=\"visibility: hidden; background: red\"></div>",
        "<div style=\"background-color: red\"></div>",
        "<div style=\"border: 2px solid blue\"></div>",
        "<div style=\"box-shadow: 1px 2px 3px red\"></div>",
        "<div style=\"outline: 2px solid red\"></div>",
        "<div style=\"-webkit-box-decoration-break: clone; border: 4px solid red\"></div>",
        "<div style=\"-webkit-box-decoration-break: slice; border: 4px solid red\"></div>",
    ];
    for html in cases {
        let (pool, style, _, node, cv) = styled(html, "div");
        let tree = empty_tree();
        let view = LayoutView::for_paint(&tree);
        let fragment = view.piece(wave_layout::FragmentId::from_index(0).expect("fragment"));
        let ctx = context(None);
        let mut sink = Sink::default();
        paint_inline_box(
            &mut sink,
            &ctx,
            view,
            fragment,
            &pool,
            style,
            node,
            Some(node),
            None,
            target,
            1.0,
            piece,
        );
        if !matches!(
            cv.get_inherited_box().visibility,
            style::values::computed::Visibility::Visible
        ) {
            assert!(sink.fills.is_empty() && sink.parts.is_empty(), "{html}");
            continue;
        }
        let radii = st::border_radii(&cv, target);
        assert_eq!(
            sink.shadows,
            st::extract_box_shadows(&cv, target, radii),
            "{html}"
        );
        let border = st::computed_border_widths(&cv);
        let edges = bt::stylo::inline_piece_edges(&cv, target, piece, border);
        let mut expected = Sink::default();
        if border.top > 0.0 || border.right > 0.0 || border.bottom > 0.0 || border.left > 0.0 {
            let spec = st::extract_border_spec_with_radii(&cv, edges.border, edges.radii);
            paint_borders(&mut expected, target, &spec);
        }
        assert!(sink.fills.len() >= expected.fills.len(), "{html}");
        let has_border = sink.parts.contains(&PaintPartKind::Border);
        let expected_border = !expected.fills.is_empty();
        assert_eq!(has_border, expected_border, "{html}");
        let has_outline = sink.parts.contains(&PaintPartKind::Outline);
        assert_eq!(has_outline, st::extract_outline(&cv).is_some(), "{html}");
    }
}

#[test]
fn inline_box_opacity_and_decoration_fallback() {
    let (pool, style, _, node, _) = styled("<div style=\"background: red\"></div>", "div");
    let target = crate::rect(0.0, 0.0, 20.0, 10.0);
    let tree = empty_tree();
    let view = LayoutView::for_paint(&tree);
    let fragment = view.piece(wave_layout::FragmentId::from_index(0).expect("fragment"));
    let ctx = context(None);
    let mut sink = Sink::default();
    paint_inline_box(
        &mut sink,
        &ctx,
        view,
        fragment,
        &pool,
        style,
        node,
        None,
        None,
        target,
        0.5,
        bt::InlinePiece::default(),
    );
    assert_eq!(sink.opacities, vec![0.5]);
    assert_eq!(sink.events, vec!["opacity", "/opacity"]);
    let mut sink = Sink::default();
    let mut ctx = context(None);
    ctx.text_color = Rgba8::new(9, 8, 7, 255);
    paint_inline_decoration(
        &mut sink,
        &ctx,
        &styled_doc_styles("<div></div>"),
        view,
        fragment,
        None,
        target,
        0.25,
        bt::InlinePiece::default(),
    );
    assert_eq!(sink.fills, vec![(target, Rgba8::new(9, 8, 7, 255))]);
    assert_eq!(sink.opacities, vec![0.25]);
    ctx.fragment_hidden = true;
    let mut sink = Sink::default();
    paint_inline_decoration(
        &mut sink,
        &ctx,
        &styled_doc_styles("<div></div>"),
        view,
        fragment,
        None,
        target,
        1.0,
        bt::InlinePiece::default(),
    );
    assert!(sink.fills.is_empty());
}

fn styled_doc_styles(html: &str) -> sand::cascade::DocumentStyles {
    wave_dom::sand_dom::styled_by_both(html).1
}

#[test]
fn pseudo_inline_box_paints_background() {
    let html = "<style>div::before { content: \"\"; background-color: red }</style><div></div>";
    let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
    let node = doc
        .query_selector(doc.root(), "div")
        .expect("selector")
        .expect("node");
    let style = styles
        .pseudo_style_for(node.index() as usize, PseudoElement::Before)
        .expect("pseudo style");
    let pseudo = PseudoBox {
        origin: node,
        style,
    };
    let target = crate::rect(0.0, 0.0, 20.0, 10.0);
    let tree = empty_tree();
    let view = LayoutView::for_paint(&tree);
    let fragment = view.piece(wave_layout::FragmentId::from_index(0).expect("fragment"));
    let ctx = context(Some(&doc));
    let mut cache = LineInlineCache::default();
    let mut sink = Sink::default();
    paint_pseudo_inline_box(
        &mut sink,
        &ctx,
        &styles,
        view,
        fragment,
        &mut cache,
        &pseudo,
        None,
        target,
        bt::InlinePiece::default(),
    );
    assert_eq!(sink.events, vec!["pseudo", "/pseudo"]);
    assert_eq!(
        sink.fills.first().map(|(_, color)| *color),
        Some(Rgba8::new(255, 0, 0, 255))
    );
}
