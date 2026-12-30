use super::*;
use style::values::specified::box_::{BreakBetween, BreakWithin};
use wave_dom::sand_dom::styled_by_both;
use wave_dom::Document;

fn with_style(css: &str) -> (Document, DocumentStyles, NodeId) {
    let (doc, styles) = styled_by_both(&format!("<div id=t style=\"{css}\"></div>"));
    let node = doc.query_selector(doc.root(), "#t").unwrap().unwrap();
    (doc, styles, node)
}

fn srgb(css: &str) -> Option<[f32; 4]> {
    let color = match parse_computed_color(css)? {
        SpecifiedColor::Absolute(color) => color,
        SpecifiedColor::CurrentColor => Color::BLACK,
        _ => return None,
    };
    let srgb = color.convert(ColorSpace::Srgb);
    let [r, g, b] = srgb.components;
    Some([r, g, b, srgb.alpha])
}

#[test]
fn parses_modern_and_legacy_colors() {
    assert_eq!(srgb("red"), Some([1.0, 0.0, 0.0, 1.0]));
    assert_eq!(srgb("rgb(0 0 255)"), Some([0.0, 0.0, 1.0, 1.0]));
    assert_eq!(
        srgb("color-mix(in srgb, red, blue)"),
        Some([0.5, 0.0, 0.5, 1.0])
    );
    assert!(srgb("oklch(0.6 0.2 250)").is_some());
    assert!(srgb("rgb(from red g r b)").is_some());
    assert!(matches!(
        parse_computed_color("currentcolor"),
        Some(SpecifiedColor::CurrentColor)
    ));
}

#[test]
fn parses_none_channels_and_rejects_invalid_colors() {
    assert!(srgb("rgb(none none none)").is_some());
    assert!(srgb("hsl(120 80% none)").is_some());
    assert_eq!(srgb("rgb(100%, 0, 0)"), None);
    assert_eq!(srgb("not-a-color"), None);
    assert_eq!(srgb("red bogus"), None);
    assert_eq!(srgb(""), None);
}

#[test]
fn break_values_match_stylo() {
    let cases = "|break-before: page|break-after: column|break-inside: avoid-page";
    let forces = |v: BreakBetween| {
        !matches!(
            v,
            BreakBetween::Auto | BreakBetween::Column | BreakBetween::Region
        ) && !matches!(v, BreakBetween::Avoid | BreakBetween::AvoidPage)
            && !matches!(v, BreakBetween::AvoidColumn | BreakBetween::AvoidRegion)
    };
    let forced = |v: BreakValue| matches!(v, BreakValue::Always | BreakValue::Page);
    for css in cases.split('|') {
        let (doc, styles, node) = with_style(css);
        let cv = doc.computed_style(node).expect("stylo style");
        let block = cv.get_box();
        let inside = *block.get_break_inside();
        let expected = (
            forces(*block.get_break_before()),
            forces(*block.get_break_after()),
            matches!(inside, BreakWithin::Avoid | BreakWithin::AvoidPage),
        );
        let (before, after, inside) =
            break_values(&styles.pool, styles.style_for(node.index() as usize));
        let actual = (forced(before), forced(after), inside == BreakValue::Avoid);
        assert_eq!(actual, expected, "{css}");
    }
}
