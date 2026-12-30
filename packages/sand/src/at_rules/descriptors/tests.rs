use super::{DescriptorBlock, DescriptorKind};
use crate::at_rules::counter_style::{parse, parse_name};

fn counter(css: &str) -> DescriptorBlock {
    DescriptorBlock::parse(DescriptorKind::CounterStyle, css)
}

#[test]
fn a_rule_that_defines_no_style_is_still_a_rule() {
    assert_eq!(counter("").css_text(), "");
    assert_eq!(
        counter("nothing: 1; prefix: '('").css_text(),
        "prefix: \"(\";"
    );
    assert_eq!(
        counter("system: numeric; symbols: x").css_text(),
        "system: numeric; symbols: x;"
    );
    assert_eq!(
        counter("speak-as: NUMBERS").css_text(),
        "speak-as: numbers;"
    );
    for name in ["none", "", "a;", "a {}"] {
        assert_eq!(parse_name(name), None, "{name}");
    }
    assert_eq!(parse_name("a").as_deref(), Some("a"));
}

#[test]
fn a_script_can_complete_a_rule_that_defines_no_style() {
    assert!(parse("a", "system: numeric").is_none());
    let mut numeric = counter("system: numeric");
    assert!(numeric.set("symbols", "x y"));
    assert!(numeric.css_text().contains("symbols: x y;"));
    assert!(parse("a", &numeric.css_text()).is_some());
    let mut incomplete = counter("system: numeric");
    assert!(!incomplete.set("symbols", "x"));
    assert!(!incomplete.set("system", "cyclic"));
    assert!(incomplete.set("suffix", "':'"));
    assert!(incomplete.css_text().contains("suffix: \":\";"));
    assert_eq!(parse_name("b").as_deref(), Some("b"));
    assert_eq!(incomplete.css_text(), "system: numeric; suffix: \":\";");
}

#[test]
fn invalid_sets_leave_each_kind_unchanged() {
    let mut face = DescriptorBlock::parse(
        DescriptorKind::FontFace,
        "font-family: A; src: url(a.woff2); font-weight: 700;",
    );
    let before = face.css_text();
    assert!(!face.set("font-weight", "bogus"));
    assert!(!face.set("font-family", "serif"));
    assert!(!face.set("src", "bogus"));
    assert_eq!(face.css_text(), before);
    let mut style = counter("system: cyclic; symbols: x; suffix: '. ';");
    let before = style.css_text();
    assert!(!style.set("symbols", ""));
    assert!(!style.set("system", "extends decimal"));
    assert_eq!(style.css_text(), before);
}
