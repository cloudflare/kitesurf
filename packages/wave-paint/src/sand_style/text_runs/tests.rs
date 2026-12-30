use super::*;
use crate::backgrounds_text as bt;
use crate::backgrounds_text::line_box::LineInlineCache;
use crate::rect;
use crate::Rgba8;
use rustc_hash::FxHashMap;
use sand::cascade::build_rule_index;
use sand::cascade::resolve_env;
use sand::dom::{DefaultFontMetrics, DefaultMediaEnv};
use sand::limits::StyleLimits;
use style::selector_parser::PseudoElement as StyloPseudo;
use wave_dom::sand_dom::{styled_by_both, SandDom};
use wave_layout::box_tree::PseudoSource;
use wave_layout::fragment::LineItem;
use wave_layout::geometry::PhysicalPoint;

fn find(doc: &Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("selector")
        .expect("node")
}

fn context<'a>(
    doc: &'a Document,
    provider: Option<&'a dyn crate::PaintResourceProvider>,
) -> LinePaintContext<'a> {
    LinePaintContext {
        doc: Some(doc),
        frag_node: None,
        abs_origin: PhysicalPoint::default(),
        scrolled: PhysicalPoint::default(),
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(-1000.0, -1000.0, 2000.0, 2000.0),
        provider,
        fragment_hidden: false,
        inline_piece_totals: Default::default(),
        selection: None,
    }
}

fn text_run(node_id: Option<NodeId>, generated_by: Option<BoxId>) -> LineItem {
    LineItem::TextRun {
        node_id,
        generated_by,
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
    }
}

struct PseudoProvider(PseudoSource, BoxId);

impl crate::PaintResourceProvider for PseudoProvider {
    fn generating_pseudo(&self, box_id: BoxId) -> Option<PseudoSource> {
        (box_id == self.1).then_some(self.0)
    }
}

#[test]
fn inline_effect_chain_matches_stylo() {
    let cases = [
        "<div style='display:inline; filter:blur(2px)'><span id='s'>x</span></div>",
        "<div style='display:inline'><span id='s' style='backdrop-filter:blur(2px)'>x</span></div>",
        "<div style='display:contents; filter:blur(2px)'><span id='s'>x</span></div>",
        "<div style='display:flex'><span id='s' style='opacity:.5'>x</span></div>",
        "<div style='display:inline'><span id='s' style='clip-path:circle(50%); mix-blend-mode:multiply'>x</span></div>",
    ];
    let target = rect(10.0, 20.0, 30.0, 40.0);
    for html in cases {
        let (doc, styles) = styled_by_both(html);
        let span = find(&doc, "#s");
        let ctx = context(&doc, None);
        let mut cache = bt::line_box::LineCullCache::default();
        assert_eq!(
            inline_chain_has_filter(&ctx, &doc, &styles, span, &mut cache),
            bt::stylo::inline_chain_has_filter(&ctx, &doc, span, &mut cache),
            "{html}"
        );
        assert_eq!(
            inline_effect_step(&styles, &doc, span, target),
            bt::stylo::inline_effect_step(&doc, span, target),
            "{html}"
        );
        let mut actual_cache = LineInlineCache::default();
        let actual = inline_effect_specs(
            &ctx,
            &styles,
            span,
            None,
            None,
            Some(target),
            &mut actual_cache,
        );
        let mut expected_cache = LineInlineCache::default();
        let expected = bt::line_box::inline_effect_specs(
            &ctx,
            span,
            None,
            None,
            Some(target),
            &mut expected_cache,
        );
        assert_eq!(actual, expected, "{html}");
    }
}

#[test]
fn pseudo_effects_and_ancestor_opacity_match_stylo() {
    let html =
        "<div style='display:inline; opacity:.5; filter:blur(1px)'><span id='s' style='opacity:.5'>x</span></div>";
    let (doc, styles) = styled_by_both(html);
    let span = find(&doc, "#s");
    let ctx = context(&doc, None);
    let target = rect(0.0, 0.0, 20.0, 10.0);
    let cv = doc.computed_style(span).unwrap();
    let style = styles.style_for(span.index() as usize);
    let mut actual_cache = LineInlineCache::default();
    let actual = pseudo_effect_specs(&ctx, &styles, span, Some(style), target, &mut actual_cache);
    let mut expected_cache = LineInlineCache::default();
    let expected =
        bt::stylo::pseudo_effect_specs(&ctx, span, Some(&cv), target, &mut expected_cache);
    assert_eq!(actual, expected);
    let mut actual_cache = FxHashMap::default();
    let mut expected_cache = FxHashMap::default();
    assert_eq!(
        inline_ancestor_opacity(&ctx, &styles, Some(span), &mut actual_cache),
        bt::stylo::inline_ancestor_opacity(&ctx, Some(span), &mut expected_cache)
    );
}

#[test]
fn generated_text_and_run_style_match_stylo() {
    let css = "p{color:blue;font-weight:400;text-decoration:underline}\
        p::before{content:'x';color:red;font:italic 700 16px serif;opacity:.5;text-decoration:line-through}\
        p::after{content:'x';-webkit-text-fill-color:lime}\
        p::first-line{color:green;font-weight:700}";
    let html = format!("<!doctype html><style>{css}</style><p><span id='s'>x</span></p>");
    let (doc, mut styles) = styled_by_both(&html);
    let p = find(&doc, "p");
    let span = find(&doc, "#s");
    let dom = SandDom::new(&doc);
    let limits = StyleLimits::default();
    let index = build_rule_index(wave_dom::ua_css::HTML_UA_CSS, &[css], &dom, &limits);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let env = resolve_env(&media, &fonts);
    let mut resolver = PseudoResolver {
        styles: &mut styles,
        dom: &dom,
        index: &index,
        env,
        limits: &limits,
    };
    let run = text_run(Some(span), None);
    let ctx = context(&doc, None);
    let mut cache = LineInlineCache::default();
    assert_eq!(
        resolve_text_run_style(&ctx, &mut resolver, None, &run),
        bt::stylo::resolve_text_run_style(&ctx, None, &run, &mut cache)
    );
    let box_id = BoxId::from_index(0).expect("box id");
    for pseudo in [
        StyloPseudo::Before,
        StyloPseudo::After,
        StyloPseudo::FirstLine,
    ] {
        let provider = PseudoProvider(
            PseudoSource {
                origin: p,
                pseudo,
                parent: None,
            },
            box_id,
        );
        let ctx = context(&doc, Some(&provider));
        let run = if pseudo == StyloPseudo::FirstLine {
            text_run(Some(span), Some(box_id))
        } else {
            text_run(None, Some(box_id))
        };
        let mut last_sand = None;
        let mut last_stylo = None;
        let generated_sand = generated_text_for(&ctx, &mut resolver, None, &run, &mut last_sand);
        let generated_stylo = bt::stylo::generated_text_for(&ctx, None, &run, &mut last_stylo);
        assert!(generated_sand.is_some(), "{pseudo:?}");
        let mut cache = LineInlineCache::default();
        assert_eq!(
            resolve_text_run_style(&ctx, &mut resolver, generated_sand, &run),
            bt::stylo::resolve_text_run_style(&ctx, generated_stylo, &run, &mut cache),
            "{pseudo:?}"
        );
    }
}

#[test]
fn text_clip_may_apply_matches_stylo() {
    let html =
        "<div style='background-image:linear-gradient(red,blue); background-clip:text'>x</div>";
    let (doc, styles) = styled_by_both(html);
    let div = find(&doc, "div");
    let ctx = context(&doc, None);
    let run = text_run(Some(div), None);
    let mut actual_cache = FxHashMap::default();
    let mut expected_cache = FxHashMap::default();
    assert_eq!(
        text_clip_may_apply(&ctx, &styles, &run, None, &mut actual_cache),
        bt::stylo::text_clip_may_apply(&ctx, &run, None, &mut expected_cache)
    );
    let cv = doc.computed_style(div).unwrap();
    let sand = GeneratedText {
        origin: div,
        style: Some(styles.style_for(div.index() as usize)),
        is_marker: false,
        is_first_line: false,
        owns_fragment: false,
    };
    let stylo = bt::stylo::GeneratedText {
        origin: div,
        style: Some(cv),
        is_marker: false,
        is_first_line: false,
        owns_fragment: false,
    };
    let mut actual_cache = FxHashMap::default();
    let mut expected_cache = FxHashMap::default();
    assert_eq!(
        text_clip_may_apply(&ctx, &styles, &run, Some(&sand), &mut actual_cache),
        bt::stylo::text_clip_may_apply(&ctx, &run, Some(&stylo), &mut expected_cache)
    );
}

#[test]
fn cull_reach_bails_on_inline_filter() {
    let html = "<div style='display:inline; filter:blur(2px)'><span id='s' style='text-shadow:1px 2px 3px red'>x</span></div>";
    let (doc, styles) = styled_by_both(html);
    let span = find(&doc, "#s");
    let ctx = context(&doc, None);
    let mut actual_cache = bt::line_box::LineCullCache::default();
    let actual = crate::sand_style::inline_text::text_run_cull_reach(
        &ctx,
        &styles,
        &doc,
        Some(span),
        None,
        16.0,
        &mut actual_cache,
    );
    let mut expected_cache = bt::line_box::LineCullCache::default();
    let expected =
        bt::stylo::compute_run_cull_reach(&ctx, &doc, Some(span), None, 16.0, &mut expected_cache);
    assert_eq!(actual, expected);
    assert!(actual.is_none());
}
