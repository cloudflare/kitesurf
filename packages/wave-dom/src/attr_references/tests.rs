use super::*;
use crate::element::NamespaceId;
use crate::{Damage, Document};

#[test]
fn plain_names_are_told_apart_and_anything_else_may_name_every_attribute() {
    let names =
        |css: &str, attr: &str| AttrReferences::in_css(css).may_name(&LocalName::from(attr));
    for css in [
        "a::after{content:attr(data-tip)}",
        "a::after{content:ATTR( Data-Tip )}",
        "a::after{content:attr(data-tip, 'none')}",
        "a::after{content:attr(data-tip type(<length>))}",
        "a::after{content:'x' attr(title) attr(data-tip",
    ] {
        assert!(names(css, "data-tip"), "{css}");
        assert!(!names(css, "class"), "{css}");
    }
    for css in [
        "a::after{content:attr(\\64 ata-tip)}",
        "a::after{content:attr(data\\-tip)}",
        "a::after{content:attr(svg|href)}",
        "a::after{content:attr(/**/data-tip)}",
        "a::after{content:attr(data-/**/tip)}",
        "a::after{content:attr(var(--name))}",
        "a::after{content:attr(",
    ] {
        assert!(names(css, "class"), "{css}");
    }
    for css in [
        "",
        "a{color:red}",
        "a[attr]{color:red}",
        "a{width:calc(1px)}",
    ] {
        assert!(AttrReferences::in_css(css).is_empty(), "{css}");
    }
}

#[test]
fn many_attr_names_fall_back_to_may_name_every_attribute() {
    let css: String = (0..300)
        .map(|i| format!("a::after{{content:attr(a{i})}}"))
        .collect();
    let references = AttrReferences::in_css(&css);
    assert!(!references.is_empty() && references.any && references.names.is_empty());
    assert!(references.may_name(&LocalName::from("x")));
}

#[test]
fn only_a_referenced_attribute_rebuilds_generated_content() {
    let mut doc = Document::from_html(
        "<!doctype html><style>p::after{content:attr(data-tip)}</style><p data-tip=a>x</p>",
    );
    doc.resolve_styles();
    let p = doc
        .query_selector(doc.root(), "p")
        .ok()
        .flatten()
        .expect("p");
    for (attr, expected) in [("title", false), ("data-tip", true)] {
        let _ = doc.take_damage();
        doc.set_attr(p, LocalName::from(attr), NamespaceId::None, None, "b");
        assert_eq!(
            doc.damage().contains(Damage::COUNTERS),
            expected,
            "set {attr}"
        );
        let _ = doc.take_damage();
        doc.remove_attr(p, &LocalName::from(attr), NamespaceId::None);
        assert_eq!(
            doc.damage().contains(Damage::COUNTERS),
            expected,
            "remove {attr}"
        );
    }
}

#[test]
fn extended_names_stay_found_and_deduplicated() {
    let mut refs = AttrReferences::in_css("a::after{content:attr(beta) attr(alpha)}");
    refs.extend(AttrReferences::in_css(
        "a::after{content:attr(gamma) attr(ALPHA)}",
    ));
    assert_eq!(refs.names.len(), 3);
    assert!(refs.may_name(&LocalName::from("alpha")));
    assert!(refs.may_name(&LocalName::from("BETA")));
    assert!(!refs.may_name(&LocalName::from("delta")));
    let mut wild = AttrReferences::in_css("a::after{content:attr(alpha)}");
    wild.extend(AttrReferences::in_css("a::after{content:attr(var(--x))}"));
    assert!(wild.any && wild.may_name(&LocalName::from("delta")));
}

#[test]
fn escaped_attr_name_may_name_every_attribute() {
    let names =
        |css: &str, attr: &str| AttrReferences::in_css(css).may_name(&LocalName::from(attr));
    for css in [
        "input::after{content:\\61 tt(value)}",
        "input::after{content:att\\72 (value)}",
    ] {
        assert!(names(css, "value"), "{css}");
    }
    assert!(!names("a{width:calc(1px)}", "value"));
}
