use super::*;
use sand::cascade::DocumentStyles;
use ::style::properties::generated::longhands::background_attachment::single_value::computed_value::T as Attachment;
use style::values::computed::Visibility as StyloVisibility;
use style::values::computed::PositionProperty;
use style::values::specified::box_::DisplayOutside as StyloOutside;
use wave_dom::{Document, NodeId};

fn styled(html: &str) -> (Document, DocumentStyles, NodeId) {
    let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
    let node = doc
        .query_selector(doc.root(), "#t")
        .expect("selector")
        .expect("target node");
    (doc, styles, node)
}

fn case(declarations: &str) -> (Document, DocumentStyles, NodeId) {
    styled(&format!("<div id=t style=\"{declarations}\"></div>"))
}

fn sand(styles: &DocumentStyles, node: NodeId) -> StyleId {
    styles.style_for(node.index() as usize)
}

fn check_bool(
    declarations: &str,
    read: impl Fn(&StylePool, StyleId) -> bool,
    expected: impl Fn(&style::properties::ComputedValues) -> bool,
) {
    let (doc, styles, node) = case(declarations);
    let cv = doc.computed_style(node).expect("stylo style");
    let actual = read(&styles.pool, sand(&styles, node));
    assert_eq!(actual, expected(&cv), "{declarations}");
}

#[test]
fn visibility_matches_stylo() {
    let cases = [
        "",
        "visibility: visible",
        "visibility: hidden",
        "visibility: collapse",
    ];
    for declarations in cases {
        check_bool(declarations, visibility_is_visible, |cv| {
            cv.get_inherited_box().visibility == StyloVisibility::Visible
        });
    }
}
#[test]
fn fixed_background_matches_stylo() {
    let cases = [
        "",
        "background-attachment: fixed",
        "background-attachment: scroll",
        "background-image: linear-gradient(red, blue); background-attachment: fixed",
    ];
    for declarations in cases {
        check_bool(declarations, has_fixed_background, |cv| {
            cv.get_background()
                .background_attachment
                .0
                .contains(&Attachment::Fixed)
        });
    }
}

#[test]
fn display_and_position_match_stylo() {
    let displays = [
        ("", WaveDisplayMode::Block),
        ("display: inline-block", WaveDisplayMode::InlineBlock),
        ("display: contents", WaveDisplayMode::Contents),
        ("display: flex", WaveDisplayMode::Flex),
        ("display: inline-grid", WaveDisplayMode::InlineGrid),
        ("display: table-cell", WaveDisplayMode::TableCell),
        ("display: list-item", WaveDisplayMode::ListItem),
        ("display: none", WaveDisplayMode::None),
        ("display: table-caption", WaveDisplayMode::TableCaption),
    ];
    for (declarations, expected) in displays {
        let (doc, styles, node) = case(declarations);
        let actual = display(&styles.pool, sand(&styles, node));
        assert_eq!(actual, expected, "{declarations}");
        let cv = doc.computed_style(node).expect("stylo style");
        let outside = display_outside(&styles.pool, sand(&styles, node));
        let expected_outside = match cv.get_box().display.outside() {
            StyloOutside::None => DisplayOutside::None,
            StyloOutside::Block => DisplayOutside::Block,
            StyloOutside::Inline => DisplayOutside::Inline,
            StyloOutside::TableCaption => DisplayOutside::TableCaption,
            StyloOutside::InternalTable => DisplayOutside::InternalTable,
            StyloOutside::InternalRuby => DisplayOutside::InternalRuby,
        };
        assert_eq!(outside, expected_outside, "{declarations}");
    }
    let positions = [
        ("", WavePositionKind::Static, PositionProperty::Static),
        (
            "position: relative",
            WavePositionKind::Relative,
            PositionProperty::Relative,
        ),
        (
            "position: absolute",
            WavePositionKind::Absolute,
            PositionProperty::Absolute,
        ),
        (
            "position: fixed",
            WavePositionKind::Fixed,
            PositionProperty::Fixed,
        ),
        (
            "position: sticky",
            WavePositionKind::Sticky,
            PositionProperty::Sticky,
        ),
    ];
    for (declarations, expected, expected_stylo) in positions {
        let (doc, styles, node) = case(declarations);
        let actual = position(&styles.pool, sand(&styles, node));
        assert_eq!(actual, expected, "{declarations}");
        let cv = doc.computed_style(node).expect("stylo style");
        assert_eq!(
            *cv.get_box().get_position(),
            expected_stylo,
            "{declarations}"
        );
    }
}

#[test]
fn node_display_names_the_wave_display() {
    let cases = [
        ("", "Block"),
        ("display: inline-block", "InlineBlock"),
        ("display: flex", "Flex"),
        ("display: none", "None"),
    ];
    for (declarations, expected) in cases {
        let (_doc, styles, node) = case(declarations);
        assert_eq!(node_display(&styles.pool, sand(&styles, node)), expected);
    }
}

#[test]
fn outset_reach_matches_stylo_values() {
    let cases: [(&str, Option<f64>); 16] = [
        ("", Some(0.0)),
        ("filter: blur(1px)", None),
        ("filter: brightness(2)", Some(0.0)),
        ("box-shadow: 0 0 4px", Some(10.0)),
        ("box-shadow: 3px 4px 0", Some(5.0)),
        ("box-shadow: inset 0 0 4px", Some(0.0)),
        ("box-shadow: 0 0 4px, 1px 1px 2px 2px", Some(10.0)),
        ("text-shadow: 0 0 4px", Some(10.0)),
        ("outline: 2px solid", Some(2.0)),
        ("outline: 2px solid; outline-offset: 3px", Some(5.0)),
        ("outline: 2px solid; outline-offset: -2px", Some(0.0)),
        ("outline: none; outline-width: 3px", Some(0.0)),
        ("border-collapse: collapse; border: 4px solid", Some(4.0)),
        (
            "border-image:linear-gradient(red,red) 1 fill;border-image-outset:40px",
            Some(40.0),
        ),
        ("border-image-outset:40px", Some(0.0)),
        (
            "border:10px solid transparent;border-image:linear-gradient(red,red) 1 fill;border-image-outset:2",
            Some(20.0),
        ),
    ];
    for (declarations, expected) in cases {
        let (_doc, styles, node) = case(declarations);
        let actual = outset_reach(&styles.pool, sand(&styles, node));
        assert_eq!(actual, expected, "{declarations}");
    }
}

#[test]
fn filter_reach_matches_stylo_values() {
    let cases: [(&str, f64); 6] = [
        ("", 0.0),
        ("filter: blur(2px)", 6.0),
        ("filter: brightness(2)", 0.0),
        ("backdrop-filter: blur(2px)", 6.0),
        ("backdrop-filter: drop-shadow(3px 4px 1px red)", 8.0),
        ("filter: url(#f)", f64::INFINITY),
    ];
    for (declarations, expected) in cases {
        let (_doc, styles, node) = case(declarations);
        let actual = filter_reach(&styles.pool, sand(&styles, node));
        assert_eq!(actual, expected, "{declarations}");
    }
}

#[test]
fn font_families_match_stylo() {
    let cases = [
        "",
        "font-family: serif",
        "font-family: Arial, sans-serif",
        "font-family: monospace; font-variant-caps: small-caps",
    ];
    for declarations in cases {
        let (doc, styles, node) = case(declarations);
        let cv = doc.computed_style(node).expect("stylo style");
        let expected = wave_layout::style_extract::extract_box_style(&cv).font_families;
        let actual = font_families(&styles.pool, sand(&styles, node));
        assert_eq!(actual, expected, "{declarations}");
    }
}
