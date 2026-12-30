use super::*;
use sand::cascade::{AuthorSheet, DocumentIndex};
use sand::conditional::changed_media_selectors;
use sand::dom::{DefaultFontMetrics, DefaultMediaEnv};
use sand::SandConfig;
use style::computed_value_flags::ComputedValueFlags;

use crate::sand_dom::{collect_author_sheets, styled_by_both, OwnedAuthorSheet};

fn env(width: f32) -> DefaultMediaEnv {
    DefaultMediaEnv {
        width,
        ..Default::default()
    }
}

fn sand_only(html: &str, width: f32) -> (Document, DocumentStyles) {
    let mut doc = Document::from_html(html);
    doc.set_viewport(Viewport {
        width,
        height: 720.0,
        hidpi_scale: 1.0,
    });
    let dom = SandDom::new(&doc);
    let config = SandConfig {
        ua_stylesheet: crate::ua_css::HTML_UA_CSS.to_owned(),
        ..SandConfig::default()
    };
    let owned = collect_author_sheets(&doc);
    let sheets: Vec<AuthorSheet<'_>> = owned.iter().map(OwnedAuthorSheet::as_sheet).collect();
    let index = DocumentIndex::build_with_owners(&dom, &dom, &config, &sheets);
    let styles = index.resolve(&DefaultFontMetrics);
    (doc, styles)
}

#[test]
fn viewport_unit_flag_matches_stylo() {
    let html = "<!doctype html><style>#a{width:10vw} #b{width:calc(10px + 2vw);height:3vh} #c{color:red} #d{font-size:10vw}</style><div id=a></div><div id=b></div><div id=c></div><div id=d></div>";
    let (doc, styles) = styled_by_both(html);
    for (id, expected) in [("a", true), ("b", true), ("c", false), ("d", true)] {
        let node = doc.get_element_by_id(id).expect("element");
        let sand = styles
            .pool
            .uses_viewport_units(styles.style_for(node.index() as usize));
        let stylo = crate::stylo_bridge::computed_style(&doc, node)
            .expect("stylo")
            .flags
            .intersects(ComputedValueFlags::USES_VIEWPORT_UNITS);
        assert_eq!(sand, expected, "{id}");
        assert_eq!(sand, stylo, "{id}");
    }
}

#[test]
fn flipped_selectors_follow_media_conditions() {
    let limits = StyleLimits::default();
    let (wide, narrow) = (env(1200.0), env(900.0));
    let css = "@media (max-width: 1000px) { .x, li::before { color: red } }";
    let found = Some(vec![".x, li::before".to_owned()]);
    assert_eq!(
        changed_media_selectors(css, &wide, &narrow, true, true, &limits),
        found
    );
    assert_eq!(
        changed_media_selectors(css, &wide, &wide, true, true, &limits),
        Some(Vec::new())
    );
    let nested = "@layer base { @supports (color: red) { @media (max-width: 1000px) {
        @media (min-width: 800px) { #b { color: red } }
        @media (min-width: 950px) { #c { color: red } }
    } } }";
    assert_eq!(
        changed_media_selectors(nested, &wide, &narrow, true, true, &limits),
        Some(vec!["#b".to_owned()])
    );
}

#[test]
fn flipped_rules_that_restyle_more_than_selectors_need_all() {
    let limits = StyleLimits::default();
    let (wide, narrow) = (env(1200.0), env(900.0));
    for rule in [
        "ul:has(.x) { color: red }",
        "li::first-line { color: red }",
        "@layer late { .x { color: red } }",
        "@container (min-width: 1px) { .x { color: red } }",
        "@keyframes k { to { color: red } }",
        "@font-face { font-family: f; src: url(f.woff) }",
        "@property --p { syntax: '*'; inherits: false }",
        "ul { & .x { color: red } }",
    ] {
        let css = format!("@media (max-width: 1000px) {{ {rule} }}");
        assert_eq!(
            changed_media_selectors(&css, &wide, &narrow, true, true, &limits),
            None,
            "{rule}"
        );
    }
}

#[test]
fn conditional_epoch_only_for_unjudged_flips() {
    let (wide, narrow) = (env(1200.0), env(900.0));
    let judged = "@media (max-width: 1000px) { .x { color: red } }";
    let unjudged = "@media (max-width: 1000px) { ul:has(.x) { color: red } }";
    assert!(!rules_media_changed_need_epoch(judged, &wide, &narrow));
    assert!(rules_media_changed_need_epoch(unjudged, &wide, &narrow));
    let sheet = Some("(max-width: 1000px)");
    assert!(!sheet_conditional_rules_need_epoch(
        ".x { color: red }",
        sheet,
        &wide,
        &narrow
    ));
    assert!(sheet_conditional_rules_need_epoch(
        "@keyframes k { to { color: red } }",
        sheet,
        &wide,
        &narrow
    ));
    assert!(!origins_need_epoch(
        &[(".x { color: red }", None)],
        &wide,
        &narrow
    ));
}

#[test]
fn media_change_plan_picks_elements_viewport_units_or_all() {
    let css = "@media (max-width: 1000px) { #a { color: red } } #c { width: 10vw }";
    let html = format!("<!doctype html><style>{css}</style><div id=a></div><div id=c></div>");
    let (doc, styles) = sand_only(&html, 1200.0);
    let by_id = |id: &str| doc.get_element_by_id(id).expect("element");
    let (wide, narrow) = (env(1200.0), env(900.0));
    let sheets = [(css, None)];
    assert_eq!(
        restyle_for_media_change(&doc, &styles, &sheets, &wide, &wide),
        MediaRestyle::Nothing
    );
    match restyle_for_media_change(&doc, &styles, &sheets, &wide, &narrow) {
        MediaRestyle::Elements(ids) => {
            assert!(ids.contains(&by_id("a")) && ids.contains(&by_id("c")));
        }
        other => panic!("{other:?}"),
    }
    let no_media = [("#c { width: 10vw }", None)];
    assert_eq!(
        restyle_for_media_change(&doc, &styles, &no_media, &wide, &narrow),
        MediaRestyle::ViewportUnits(vec![by_id("c")])
    );
    let dark = DefaultMediaEnv { dark: true, ..wide };
    let scheme = [(
        "@media (prefers-color-scheme: dark) { #a { color: red } }",
        None,
    )];
    assert_eq!(
        restyle_for_media_change(&doc, &styles, &scheme, &wide, &dark),
        MediaRestyle::Elements(vec![by_id("a")])
    );
    let all = [(
        "@media (max-width: 1000px) { ul:has(.x) { color: red } }",
        None,
    )];
    assert_eq!(
        restyle_for_media_change(&doc, &styles, &all, &wide, &narrow),
        MediaRestyle::All
    );
    let sheet = [("#a { color: red }", Some("(max-width: 1000px)"))];
    assert_eq!(
        restyle_for_media_change(&doc, &styles, &sheet, &wide, &narrow),
        MediaRestyle::Elements(vec![by_id("a"), by_id("c")])
    );
}

#[test]
fn viewport_unit_elements_and_recascade_candidates() {
    let html = "<!doctype html><style>#a { width: 10vw } #b { color: red }</style><div id=a></div><div id=b></div>";
    let (doc, styles) = sand_only(html, 1200.0);
    let a = doc.get_element_by_id("a").expect("a");
    let b = doc.get_element_by_id("b").expect("b");
    assert_eq!(invalidate_viewport_unit_styles(&doc, &styles), vec![a]);
    let all = recascade_styles(&doc, &styles);
    assert!(all.contains(&a) && all.contains(&b));
}

#[test]
fn media_env_and_query_matching() {
    let limits = StyleLimits::default();
    let viewport = Viewport {
        width: 800.0,
        height: 600.0,
        hidpi_scale: 2.0,
    };
    let media = make_media_data(
        viewport,
        QuirksMode::NoQuirks,
        true,
        true,
        crate::MediaFeatures::default(),
    );
    assert_eq!(media.width, 800.0);
    assert_eq!(media.height, 600.0);
    assert_eq!(media.dpr, 2.0);
    assert_eq!(media.media_type, MediaType::Print);
    assert!(media.dark);
    assert!(media_list_matches(
        "print and (min-width: 600px)",
        &media,
        &limits
    ));
    assert!(media_list_matches(
        "(prefers-color-scheme: dark)",
        &media,
        &limits
    ));
    assert!(!media_list_matches("screen", &media, &limits));
}
