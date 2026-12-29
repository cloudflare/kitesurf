use super::*;

fn px(value: f32, important: bool) -> Option<Declared<Margin>> {
    Some(Declared::new(
        Margin::Length(ResolvedLengthPct::Px(value)),
        important,
    ))
}

fn size(value: &str) -> Option<PageSize> {
    PageRule::parse("", &format!("size: {value};"))
        .and_then(|rule| rule.size)
        .map(|declared| declared.value)
}

#[test]
fn parses_selectors_and_descriptors() {
    let rule = PageRule::parse(
        ":first",
        "size: A4 landscape; page-orientation: rotate-left; \
             margin-top: 12px !important; margin-right: auto; \
             margin-bottom: 10%; margin-left: 0;",
    )
    .expect("page rule");
    assert_eq!(rule.selector.name, None);
    assert!(rule.selector.pseudo.first && !rule.selector.pseudo.left);
    assert_eq!(
        rule.size,
        Some(Declared::new(
            PageSize::Paper(PaperSize::A4, PageSizeOrientation::Landscape),
            false,
        ))
    );
    assert_eq!(
        rule.orientation,
        Some(Declared::new(PageOrientation::RotateLeft, false))
    );
    assert_eq!(rule.margins.top, px(12.0, true));
    assert_eq!(rule.margins.right, Some(Declared::new(Margin::Auto, false)));
    assert_eq!(
        rule.margins.bottom,
        Some(Declared::new(
            Margin::Length(ResolvedLengthPct::Pct(10.0)),
            false,
        ))
    );
    assert_eq!(rule.margins.left, px(0.0, false));
}

#[test]
fn drops_only_the_invalid_descriptor() {
    let rule = PageRule::parse(
        "",
        "size: bogus; margin-top: 10px; page-orientation: sideways;",
    )
    .expect("page rule");
    assert_eq!(rule.size, None);
    assert_eq!(rule.orientation, None);
    assert_eq!(rule.margins.top, px(10.0, false));
}

#[test]
fn later_duplicates_win_unless_an_earlier_one_is_important() {
    let rule = PageRule::parse(
        "",
        "margin-top: 1px; margin-top: 2px; margin-bottom: 3px !important; \
             margin-bottom: 4px; size: 10px; size: 20px;",
    )
    .expect("page rule");
    assert_eq!(rule.margins.top, px(2.0, false));
    assert_eq!(rule.margins.bottom, px(3.0, true));
    assert_eq!(
        rule.size,
        Some(Declared::new(PageSize::Size(20.0, 20.0), false))
    );
}

#[test]
fn parses_escaped_names_and_rejects_quoted_page_names() {
    let rule = PageRule::parse("My\\ Page:left", "").expect("page rule");
    assert_eq!(rule.selector.name.as_deref(), Some("My Page"));
    assert!(rule.selector.pseudo.left);
    assert_eq!(PageRule::parse("\"Quoted\"", ""), None);
}

#[test]
fn accepts_the_selectors_chrome_159_accepts() {
    for prelude in ["", "auto", "inherit", ":FIRST", " a:left "] {
        assert!(PageRule::parse(prelude, "").is_some(), "{prelude}");
    }
    let rejected = [
        ":first, :left",
        "a, b:left",
        ":first,",
        "a :first",
        "a:first:left",
        ":first :left",
        ": first",
        "a:bogus",
        "a:",
    ];
    for prelude in rejected {
        assert_eq!(PageRule::parse(prelude, ""), None, "{prelude}");
    }
}

#[test]
fn parses_landscape_and_named_sizes() {
    let paper = |name: PaperSize, orientation: PageSizeOrientation| {
        Some(PageSize::Paper(name, orientation))
    };
    assert_eq!(
        size("a4"),
        paper(PaperSize::A4, PageSizeOrientation::Portrait)
    );
    assert_eq!(
        size("a4 landscape"),
        paper(PaperSize::A4, PageSizeOrientation::Landscape)
    );
    assert_eq!(
        size("landscape a4"),
        paper(PaperSize::A4, PageSizeOrientation::Landscape)
    );
    assert_eq!(
        size("landscape"),
        Some(PageSize::Orientation(PageSizeOrientation::Landscape))
    );
    assert_eq!(
        size("letter"),
        paper(PaperSize::Letter, PageSizeOrientation::Portrait)
    );
    assert_eq!(
        size("jis-b4"),
        paper(PaperSize::JisB4, PageSizeOrientation::Portrait)
    );
    assert_eq!(size("auto"), Some(PageSize::Auto));
    assert_eq!(size("100px"), Some(PageSize::Size(100.0, 100.0)));
    assert_eq!(size("100px 200px"), Some(PageSize::Size(100.0, 200.0)));
}

#[test]
fn expands_margin_shorthand_with_importance() {
    let rule = PageRule::parse("", "margin: 1px 2px !important;").expect("page rule");
    assert_eq!(rule.margins.top, px(1.0, true));
    assert_eq!(rule.margins.right, px(2.0, true));
    assert_eq!(rule.margins.bottom, px(1.0, true));
    assert_eq!(rule.margins.left, px(2.0, true));
}

#[test]
fn canonicalizes_selector_lists_and_rejects_invalid_ones() {
    let canonical = |text: &str| canonicalize_selectors(text);
    assert_eq!(canonical("").as_deref(), Some(""));
    assert_eq!(canonical("  A , b:FIRST ").as_deref(), Some("A, b:first"));
    assert_eq!(canonical(":left").as_deref(), Some(":left"));
    assert_eq!(
        canonical("name1\\{\\}name2, Foo:first:LEFT").as_deref(),
        Some("name1\\{\\}name2, Foo:first:left")
    );
    assert_eq!(canonical("a:first:left").as_deref(), Some("a:first:left"));
    assert_eq!(canonical("--dashed").as_deref(), Some("--dashed"));
    for bad in ["bogus:visited", "a,", ",", "a,,b", "a :first"] {
        assert_eq!(canonical(bad), None, "{bad}");
    }
}
