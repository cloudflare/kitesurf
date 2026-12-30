use super::*;
use style::values::specified::box_::{BreakBetween, BreakWithin};
use wave_dom::sand_dom::styled_by_both;
use wave_dom::Document;

fn with_style(css: &str) -> (Document, DocumentStyles, NodeId) {
    let (doc, styles) = styled_by_both(&format!("<div id=t style=\"{css}\"></div>"));
    let node = doc.query_selector(doc.root(), "#t").unwrap().unwrap();
    (doc, styles, node)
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
