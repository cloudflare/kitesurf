// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::LocalName;
use style::color::AbsoluteColor;

use crate::stylo_bridge::{computed_style, reset_restyle_count, restyle_count};
use crate::{Document, NamespaceId, NodeId, ShadowRootMode, Viewport};

fn styled(css: &str) -> Document {
    let mut doc = Document::from_html(&format!(
        "<!doctype html><style>{css}</style><ul id=list><li id=a class=x><li id=b><li id=c></ul>"
    ));
    set_width(&mut doc, 1200.0);
    doc.resolve_styles();
    doc
}

fn set_width(doc: &mut Document, width: f32) {
    doc.set_viewport(Viewport {
        width,
        height: 720.0,
        hidpi_scale: 1.0,
    });
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect("an element")
}

fn is_red(doc: &Document, id: &str) -> bool {
    let style = computed_style(doc, by_id(doc, id)).expect("a style");
    *style.get_color() == AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
}

fn reds(doc: &Document) -> Vec<&'static str> {
    let ids = ["a", "b", "c"];
    ids.into_iter().filter(|id| is_red(doc, id)).collect()
}

fn sand_color(doc: &Document, id: &str) -> String {
    let node = by_id(doc, id);
    let styles = doc.styles();
    let style = styles.style_for(node.index() as usize);
    styles
        .pool
        .serialize_property(style, "color")
        .expect("a color")
}

#[test]
fn only_what_a_flipped_rule_matches_restyles() {
    let mut doc = styled("@media (max-width: 1000px) { .x, li::before { color: red } }");
    let mut other = styled("@media (max-width: 1000px) { .x { color: red } }");
    for (width, red) in [(900.0, vec!["a"]), (1200.0, vec![])] {
        for (doc, restyled) in [(&mut doc, 3), (&mut other, 1)] {
            set_width(doc, width);
            assert!(!doc.full_restyle_needed);
            reset_restyle_count();
            doc.resolve_styles();
            assert_eq!(restyle_count(), restyled);
            assert_eq!(reds(doc), red);
        }
    }
}

#[test]
fn a_flip_restyles_next_to_viewport_units() {
    let mut doc = styled("#a { width: 10vw } @media (max-width: 1000px) { #b { color: red } }");
    set_width(&mut doc, 900.0);
    assert!(!doc.full_restyle_needed);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["b"]);
}

#[test]
fn a_flip_inside_of_other_conditions_is_found() {
    let mut doc = styled(
        "@layer base { @supports (color: red) { @media (max-width: 1000px) {
             @media (min-width: 800px) { #b { color: red } }
             @media (min-width: 950px) { #c { color: red } }
         } } }",
    );
    set_width(&mut doc, 900.0);
    assert!(!doc.full_restyle_needed);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["b"]);
}

#[test]
fn rules_that_do_more_than_style_their_elements_restyle_all() {
    for rules in [
        "ul:has(.x) { color: red }",
        "li::first-line { color: red }",
        "@layer late { .x { color: red } }",
        "@container (min-width: 1px) { .x { color: red } }",
        "@keyframes k { to { color: red } }",
        "@font-face { font-family: f; src: url(f.woff) }",
        "@property --p { syntax: '*'; inherits: false }",
        "ul { & .x { color: red } }",
    ] {
        let mut doc = styled(&format!("@media (max-width: 1000px) {{ {rules} }}"));
        set_width(&mut doc, 900.0);
        assert!(doc.full_restyle_needed, "{rules}");
    }
    let mut doc = styled("ul { @media (max-width: 1000px) { & .x { color: red } } }");
    set_width(&mut doc, 900.0);
    assert!(doc.full_restyle_needed);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["a"]);
}

/// The new rule matched no element that restyled, yet `b` has to notice that it becomes the first.
#[test]
fn a_flipped_rule_sees_later_changes_of_the_page() {
    let mut doc = styled("@media (max-width: 1000px) { li:not(.x):first-child { color: red } }");
    set_width(&mut doc, 900.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), [""; 0]);
    let first = by_id(&doc, "a");
    doc.remove_node(first);
    doc.resolve_styles();
    assert!(is_red(&doc, "b"));
}

#[test]
fn a_flip_after_an_unsettled_change_restyles_all() {
    let mut doc = styled("@media (min-width: 1000px) { .x ~ #c { color: red } }");
    assert_eq!(reds(&doc), ["c"]);
    let first = by_id(&doc, "a");
    let class = LocalName::from("class");
    assert!(doc.set_attr(first, class, NamespaceId::None, None, ""));
    set_width(&mut doc, 900.0);
    assert!(doc.full_restyle_needed);
    doc.resolve_styles();
    assert_eq!(reds(&doc), [""; 0]);
}

#[test]
fn a_flip_updates_sand_styles_too() {
    let mut doc = styled("@media (max-width: 1000px) { .x { color: red } }");
    let always = styled(".x { color: red }");
    let color = |doc: &Document, id: &str| {
        let node = by_id(doc, id);
        let styles = doc.styles();
        let style = styles.style_for(node.index() as usize);
        styles.pool.serialize_property(style, "color")
    };
    assert_ne!(color(&doc, "a"), color(&always, "a"));
    assert_ne!(color(&doc, "b"), color(&always, "a"));
    set_width(&mut doc, 900.0);
    doc.resolve_styles();
    assert_eq!(color(&doc, "a"), color(&always, "a"));
    set_width(&mut doc, 1200.0);
    doc.resolve_styles();
    assert_ne!(color(&doc, "a"), color(&always, "a"));
}

#[test]
fn a_flip_parses_a_sheet_at_most_once() {
    let mut doc = styled("@media (max-width: 1000px) { .x { color: red } }");
    crate::sand_sheets::reset_sheet_parse_count();
    set_width(&mut doc, 900.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["a"]);
    assert_eq!(crate::sand_sheets::sheet_parse_count(), 1);
    crate::sand_sheets::reset_sheet_parse_count();
    set_width(&mut doc, 1200.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), [""; 0]);
    assert_eq!(crate::sand_sheets::sheet_parse_count(), 0);
}

#[test]
fn a_flip_that_changes_nothing_restyles_nothing() {
    let mut doc = styled("@media (min-width: 500px) { .x { color: red } }");
    set_width(&mut doc, 900.0);
    reset_restyle_count();
    doc.resolve_styles();
    assert_eq!(restyle_count(), 0);
    assert_eq!(reds(&doc), ["a"]);
}

#[test]
fn media_inside_scope_flips() {
    let mut doc = styled("@scope (#list) { @media (max-width: 1000px) { .x { color: red } } }");
    set_width(&mut doc, 900.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["a"]);
}

#[test]
fn a_linked_sheet_media_attribute_flips() {
    let mut doc = Document::from_html(
        "<!doctype html><link id=l rel=stylesheet><ul id=list><li id=a class=x><li id=b><li id=c></ul>",
    );
    let link = by_id(&doc, "l");
    doc.add_linked_stylesheet(link, ".x { color: red }", Some("(max-width: 1000px)"));
    set_width(&mut doc, 1200.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), [""; 0]);
    set_width(&mut doc, 900.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["a"]);
}

#[test]
fn a_print_media_flip_restyles_its_elements() {
    let mut doc = styled("@media print { .x { color: red } }");
    assert_eq!(reds(&doc), [""; 0]);
    doc.set_media_type(true);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["a"]);
}

#[test]
fn a_dark_scheme_flip_restyles_its_elements() {
    let mut doc = styled("@media (prefers-color-scheme: dark) { .x { color: red } }");
    assert_eq!(reds(&doc), [""; 0]);
    doc.set_color_scheme(true);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["a"]);
}

#[test]
fn sand_styles_flip_with_emulated_media_features() {
    let mut doc = Document::from_html(
        "<!doctype html><style>\
         @media (prefers-reduced-motion: reduce) { #a { color: red } }\
         @media (prefers-contrast: more) { #b { color: red } }\
         @media (forced-colors: active) { #c { color: red } }\
         @media (color-gamut: p3) { #d { color: red } }\
         </style><p id=a>x</p><p id=b>x</p><p id=c>x</p><p id=d>x</p>",
    );
    doc.resolve_styles();
    for id in ["a", "b", "c", "d"] {
        assert_eq!(sand_color(&doc, id), "rgb(0, 0, 0)", "{id}");
    }
    doc.set_media_features(crate::MediaFeatures {
        reduced_motion: true,
        contrast: sand::dom::PrefersContrast::More,
        forced_colors: true,
        color_gamut: sand::dom::ColorGamut::P3,
    });
    doc.resolve_styles();
    for id in ["a", "b", "c", "d"] {
        assert_eq!(sand_color(&doc, id), "rgb(255, 0, 0)", "{id}");
    }
    doc.set_media_features(crate::MediaFeatures::default());
    doc.resolve_styles();
    for id in ["a", "b", "c", "d"] {
        assert_eq!(sand_color(&doc, id), "rgb(0, 0, 0)", "{id}");
    }
}

#[test]
fn sand_styles_flip_with_print_and_dark_media() {
    let mut doc = Document::from_html(
        "<!doctype html><style>@media print { #p { color: red } } \
         @media (prefers-color-scheme: dark) { #d { color: red } }</style>\
         <p id=p>x</p><p id=d>x</p>",
    );
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "p"), "rgb(0, 0, 0)");
    assert_eq!(sand_color(&doc, "d"), "rgb(0, 0, 0)");
    doc.set_media_type(true);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "p"), "rgb(255, 0, 0)");
    doc.set_color_scheme(true);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "d"), "rgb(255, 0, 0)");
    doc.set_media_type(false);
    doc.set_color_scheme(false);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "p"), "rgb(0, 0, 0)");
    assert_eq!(sand_color(&doc, "d"), "rgb(0, 0, 0)");
}

#[test]
fn sand_styles_flip_with_a_linked_print_media_attribute() {
    let mut doc = Document::from_html("<!doctype html><link id=l rel=stylesheet><p id=p>x</p>");
    let link = by_id(&doc, "l");
    doc.add_linked_stylesheet(link, "#p { color: red }", Some("print"));
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "p"), "rgb(0, 0, 0)");
    doc.set_media_type(true);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "p"), "rgb(255, 0, 0)");
    doc.set_media_type(false);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "p"), "rgb(0, 0, 0)");
}

#[test]
fn sand_styles_flip_light_dark_with_the_color_scheme() {
    let mut doc = Document::from_html(
        "<!doctype html><style>#a { color-scheme: light dark; \
         color: light-dark(red, blue) }</style><p id=a>x</p>",
    );
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "a"), "rgb(255, 0, 0)");
    doc.set_color_scheme(true);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "a"), "rgb(0, 0, 255)");
    doc.set_color_scheme(false);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "a"), "rgb(255, 0, 0)");
}

#[test]
fn sand_styles_flip_system_colors_with_the_color_scheme() {
    let mut doc = Document::from_html(
        "<!doctype html><style>#a { color-scheme: light dark; color: CanvasText } \
         #b { color-scheme: dark; color: CanvasText }</style><p id=a>x</p><p id=b>x</p>",
    );
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "a"), "rgb(0, 0, 0)");
    assert_eq!(sand_color(&doc, "b"), "rgb(255, 255, 255)");
    doc.set_color_scheme(true);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "a"), "rgb(255, 255, 255)");
    doc.set_color_scheme(false);
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, "a"), "rgb(0, 0, 0)");
}

#[test]
fn sand_styles_flip_inside_a_shadow_root() {
    let mut doc = Document::from_html("<!doctype html><div id=host></div>");
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>@media print { #s { color: red } }</style><p id=s>x</p>",
    );
    doc.flush_slot_assignments();
    doc.settle_style_elements();
    doc.resolve_styles();
    let s = doc
        .query_selector(shadow, "#s")
        .expect("selector")
        .expect("s");
    let color = |doc: &Document| {
        let styles = doc.styles();
        let style = styles.style_for(s.index() as usize);
        styles
            .pool
            .serialize_property(style, "color")
            .expect("color")
    };
    assert_eq!(color(&doc), "rgb(0, 0, 0)");
    doc.set_media_type(true);
    doc.resolve_styles();
    assert_eq!(color(&doc), "rgb(255, 0, 0)");
    doc.set_media_type(false);
    doc.resolve_styles();
    assert_eq!(color(&doc), "rgb(0, 0, 0)");
}

#[test]
fn em_media_queries_use_the_initial_font_size() {
    let mut doc = styled("html { font-size: 30px } @media (max-width: 40em) { .x { color: red } }");
    set_width(&mut doc, 700.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), [""; 0]);
    set_width(&mut doc, 630.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), ["a"]);
}

#[test]
fn a_shadow_sheet_media_flip_updates_its_elements() {
    let mut doc = Document::from_html("<!doctype html><div id=host></div>");
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>@media (max-width: 1000px) { #s { color: red } }</style><p id=s>x</p>",
    );
    doc.flush_slot_assignments();
    doc.settle_style_elements();
    set_width(&mut doc, 1200.0);
    doc.resolve_styles();
    let s = doc
        .query_selector(shadow, "#s")
        .expect("selector")
        .expect("s");
    let red = |doc: &Document| {
        *computed_style(doc, s).expect("style").get_color()
            == AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    };
    assert!(!red(&doc));
    set_width(&mut doc, 900.0);
    doc.resolve_styles();
    assert!(red(&doc));
}

#[test]
fn a_disabled_sheet_does_not_flip() {
    let mut doc = Document::from_html(
        "<!doctype html><style id=s>@media (max-width: 1000px) { .x { color: red } }</style><ul id=list><li id=a class=x><li id=b><li id=c></ul>",
    );
    let style = by_id(&doc, "s");
    assert!(doc.set_stylesheet_disabled(style, true));
    set_width(&mut doc, 1200.0);
    doc.resolve_styles();
    set_width(&mut doc, 900.0);
    doc.resolve_styles();
    assert_eq!(reds(&doc), [""; 0]);
    assert!(!doc.full_restyle_needed);
}
