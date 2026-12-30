use super::*;

fn face(block: &str) -> FontFace {
    FontFace::parse(block).expect("font face")
}

fn url(url: &str, format: Option<&str>) -> FontSource {
    FontSource::Url {
        url: url.to_string(),
        format: format.map(str::to_string),
    }
}

#[test]
fn parses_valid_descriptors() {
    let parsed = face(
        "font-family: \"My Font\"; \
             src: url(font.woff2) format(woff2) tech(color-COLRv1, variations), local(Fallback); \
             font-weight: 300 700; font-style: oblique 10deg 20deg; \
             font-stretch: 75% 125%; unicode-range: U+26, U+4??, U+0-7F;",
    );
    assert_eq!(parsed.family, "My Font");
    assert_eq!(parsed.weight, Range::new(300.0, 700.0));
    assert_eq!(parsed.style, FontStyle::Oblique(10.0, 20.0));
    assert_eq!(parsed.stretch, Range::new(75.0, 125.0));
    assert_eq!(
        parsed.unicode_range,
        Some(vec![
            UnicodeRange::new(0x26, 0x26),
            UnicodeRange::new(0x400, 0x4FF),
            UnicodeRange::new(0, 0x7F),
        ])
    );
    assert_eq!(
        parsed.sources,
        vec![
            url("font.woff2", Some("woff2")),
            FontSource::Local("Fallback".to_string()),
        ]
    );
}

#[test]
fn drops_only_the_invalid_descriptor() {
    let parsed = face(
        "font-family: A; src: url(a.woff2); font-weight: bogus; \
             font-style: italic; font-stretch: -5%;",
    );
    assert_eq!(parsed.family, "A");
    assert_eq!(parsed.weight, Range::new(400.0, 400.0));
    assert_eq!(parsed.style, FontStyle::Italic);
    assert_eq!(parsed.stretch, Range::new(100.0, 100.0));
}

#[test]
fn later_duplicates_win() {
    let parsed = face(
        "font-family: First; font-family: Second; \
             src: url(a.woff2); src: url(b.woff2); font-weight: 100; font-weight: 700;",
    );
    assert_eq!(parsed.family, "Second");
    assert_eq!(parsed.sources, vec![url("b.woff2", None)]);
    assert_eq!(parsed.weight, Range::new(700.0, 700.0));
}

#[test]
fn parses_escaped_and_quoted_names() {
    let quoted = face("font-family: \"My\\20 Font\"; src: url(a.woff2);");
    assert_eq!(quoted.family, "My Font");
    let escaped = face("font-family: My\\ Font; src: local(\"My Font\"), local(My\\ Font);");
    assert_eq!(escaped.family, "My Font");
    assert_eq!(
        escaped.sources,
        vec![
            FontSource::Local("My Font".to_string()),
            FontSource::Local("My Font".to_string()),
        ]
    );
}

#[test]
fn keeps_several_sources_with_an_unknown_format() {
    let parsed = face(
        "font-family: A; src: local(One), url(a.woff2) format(\"woff2\"), \
             url(b.bin) format(\"bogus\"), url(c.woff) format(woff);",
    );
    assert_eq!(
        parsed.sources,
        vec![
            FontSource::Local("One".to_string()),
            url("a.woff2", Some("woff2")),
            url("b.bin", Some("bogus")),
            url("c.woff", Some("woff")),
        ]
    );
}

#[test]
fn parses_unicode_range_wildcards_and_drops_reversed_ranges() {
    let wild = face("font-family: A; src: url(a); unicode-range: U+26, U+4??, u+??????;");
    assert_eq!(
        wild.unicode_range,
        Some(vec![
            UnicodeRange::new(0x26, 0x26),
            UnicodeRange::new(0x400, 0x4FF),
            UnicodeRange::new(0, 0x10FFFF),
        ])
    );
    let reversed = face("font-family: A; src: url(a); unicode-range: U+7F-0; font-weight: 600;");
    assert_eq!(reversed.unicode_range, None);
    assert_eq!(reversed.weight, Range::new(600.0, 600.0));
}

#[test]
fn parses_oblique_angle_forms() {
    let one = face("font-family: A; src: url(a); font-style: oblique 10deg;");
    assert_eq!(one.style, FontStyle::Oblique(10.0, 10.0));
    let bare = face("font-family: A; src: url(a); font-style: oblique;");
    assert_eq!(bare.style, FontStyle::Oblique(14.0, 14.0));
}

#[test]
fn accepts_and_rejects_what_chrome_159_does() {
    let with = |descriptor: &str| face(&format!("font-family: A; src: url(a); {descriptor}"));
    assert_eq!(
        with("font-weight: 700 400").weight,
        Range::new(400.0, 700.0)
    );
    assert_eq!(with("font-weight: calc(300 + 100)").weight.max, 400.0);
    assert_eq!(with("font-stretch: 0%").stretch, Range::new(0.0, 0.0));
    assert_eq!(
        with("font-stretch: 50% 20%").stretch,
        Range::new(20.0, 50.0)
    );
    let reversed = with("font-style: oblique 20deg 10deg");
    assert_eq!(reversed.style, FontStyle::Oblique(10.0, 20.0));
    assert_eq!(with("font-family: serif").family, "A");
    assert_eq!(with("font-family: initial").family, "A");
    assert_eq!(with("font-family: \"serif\"").family, "serif");
    assert_eq!(with("font-family: \"\"").family, "");
    assert_eq!(
        with("src: url(b) format(bogus)").sources,
        vec![url("a", None)]
    );
    assert_eq!(with("src: bad, url(b)").sources, vec![url("b", None)]);
}

#[test]
fn requires_family_and_src() {
    assert_eq!(FontFace::parse("src: url(a.woff2);"), None);
    assert_eq!(FontFace::parse("font-family: A;"), None);
    assert_eq!(FontFace::parse("font-family: A; src: bogus;"), None);
}
