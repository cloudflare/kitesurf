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
        (
            "<div style='border-image:linear-gradient(red,red) 1 fill;border-image-outset:40px'></div>",
            false,
            false,
        ),
        ("<div style='border-image-outset:40px'></div>", false, false),
        ("<div style='clip-path:circle(50%)'></div>", false, false),
        (
            "<div style='mask-image:linear-gradient(red,blue)'></div>",
            false,
            false,
        ),
        ("<div style='column-rule:1px solid'></div>", false, false),
        ("<div style='display:table-cell'></div>", false, false),
        ("<div style='display:inline-table'></div>", false, false),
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
