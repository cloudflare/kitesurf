use super::*;
use crate::dom::{DefaultMediaEnv, MediaType};

fn build(css: &str, media: &DefaultMediaEnv, owner: Option<NodeId>) -> RuleIndex {
    let mut index = RuleIndex::default();
    index
        .append_sheet(css, Origin::Author, owner, media, &StyleLimits::default())
        .expect("sheet slot");
    index.publish();
    index
}

fn kinds(index: &RuleIndex) -> Vec<AtRuleKind> {
    index.at_rules().map(|rule| rule.kind).collect()
}

#[test]
fn collects_each_kind_in_order() {
    let css = "@page :first { margin: 1cm } \
                   @font-face { font-family: \"A\"; src: url(a.woff) } \
                   @counter-style thumbs { system: cyclic; symbols: \"x\"; suffix: \" \"; } \
                   @keyframes spin { from { opacity: 0; } to { opacity: 1; } }";
    let index = build(css, &DefaultMediaEnv::default(), None);
    assert_eq!(
        kinds(&index),
        vec![
            AtRuleKind::Page,
            AtRuleKind::FontFace,
            AtRuleKind::CounterStyle,
            AtRuleKind::Keyframes,
        ]
    );
    let values: Vec<_> = index.at_rules().map(|rule| rule.value).collect();
    assert!(matches!(values[0], AtRuleValue::Page { rule: Some(_), .. }));
    assert!(matches!(values[1], AtRuleValue::FontFace(_)));
    assert!(matches!(values[2], AtRuleValue::CounterStyle(_)));
    assert!(matches!(values[3], AtRuleValue::Keyframes(_)));
    assert_eq!(index.page_rules().count(), 1);
    assert_eq!(index.font_faces().count(), 1);
    assert_eq!(index.counter_styles().count(), 1);
    assert_eq!(index.keyframes().count(), 1);
}

#[test]
fn follows_media_conditions() {
    let css = "@media print { @page { margin: 1cm } } \
                   @media screen { @font-face { font-family: \"A\"; src: url(a.woff) } }";
    let screen = DefaultMediaEnv::default();
    assert_eq!(
        kinds(&build(css, &screen, None)),
        vec![AtRuleKind::FontFace]
    );
    let print = DefaultMediaEnv {
        media_type: MediaType::Print,
        ..Default::default()
    };
    assert_eq!(kinds(&build(css, &print, None)), vec![AtRuleKind::Page]);
}

#[test]
fn removed_sheet_drops_its_rules() {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let mut index = RuleIndex::default();
    let slot = index
        .append_sheet(
            "@page { margin: 1cm }",
            Origin::Author,
            None,
            &media,
            &limits,
        )
        .expect("sheet slot");
    index.publish();
    assert_eq!(kinds(&index), vec![AtRuleKind::Page]);
    assert!(index.remove_sheet(slot));
    index.publish();
    assert!(index.at_rules().next().is_none());
}

#[test]
fn keeps_the_owner_tree() {
    let shadow = NodeId(7);
    let css = "@font-face { font-family: \"S\"; src: url(s.woff) }";
    let index = build(css, &DefaultMediaEnv::default(), Some(shadow));
    let rule = index.at_rules().next().expect("font face");
    assert_eq!(rule.owner, Some(shadow));
    assert_eq!(rule.kind, AtRuleKind::FontFace);
}
