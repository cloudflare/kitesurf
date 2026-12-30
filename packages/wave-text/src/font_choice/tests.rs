use super::{lookup_key, pack_text, FontChoices, EMPTY, SLOTS};
use crate::fonts::FontId;

#[test]
fn choice_for_a_tag_with_script_and_region_is_kept() {
    let mut choices = FontChoices::default();
    let found = Some((FontId::from_index(0).expect("id"), 400.0));
    choices.get_or_resolve(1, "a", Some("zh-Hans-CN"), || found);
    let again = choices.get_or_resolve(1, "a", Some("zh-Hans-CN"), || panic!("not kept"));
    assert_eq!(again.map(|(font, _)| font.index()), Some(0));
    let other = choices.get_or_resolve(1, "a", Some("zh-Hant-TW"), || None);
    assert!(other.is_none());
}

#[test]
fn repeated_style_and_text_reuses_the_last_answer() {
    let mut choices = FontChoices::default();
    let first = choices.get_or_resolve(1, "w", None, || {
        Some((FontId::from_index(2).expect("id"), 400.0))
    });
    let again = choices.get_or_resolve(1, "w", None, || panic!("not reused"));
    assert_eq!(
        again.map(|(font, weight)| (font.index(), weight)),
        first.map(|(font, weight)| (font.index(), weight))
    );
    assert!(choices.get_or_resolve(2, "w", None, || None).is_none());
    assert!(choices.get_or_resolve(1, "x", None, || None).is_none());
    assert!(choices
        .get_or_resolve(1, "w", Some("fr"), || None)
        .is_none());
}

#[test]
fn equal_prefix_with_different_tail_does_not_reuse() {
    let mut choices = FontChoices::default();
    let first = choices.get_or_resolve(1, "abcdefghA", None, || {
        Some((FontId::from_index(0).expect("id"), 400.0))
    });
    assert_eq!(
        first.map(|(font, weight)| (font.index(), weight)),
        Some((0, 400.0))
    );
    let second = choices.get_or_resolve(1, "abcdefghB", None, || {
        Some((FontId::from_index(1).expect("id"), 700.0))
    });
    assert_eq!(
        second.map(|(font, weight)| (font.index(), weight)),
        Some((1, 700.0))
    );
    assert!(choices
        .get_or_resolve(1, "abcdefghA", Some("zh-Hans-CN"), || None)
        .is_none());
}
#[test]
fn inline_limit_text_and_language_pack_and_hash_by_words() {
    let mut choices = FontChoices::default();
    let text = "abcdefghijklmnopqrstuvwx";
    let lang = "zh-Hans-CNabcdef";
    let first = choices.get_or_resolve(1, text, Some(lang), || {
        Some((FontId::from_index(0).expect("id"), 400.0))
    });
    assert_eq!(first.map(|(font, _)| font.index()), Some(0));
    let again = choices.get_or_resolve(1, text, Some(lang), || panic!("not kept"));
    assert_eq!(again.map(|(font, _)| font.index()), Some(0));
    let other = choices.get_or_resolve(1, "abcdefghijklmnopqrstuvwy", Some(lang), || {
        Some((FontId::from_index(1).expect("id"), 700.0))
    });
    assert_eq!(
        other.map(|(font, weight)| (font.index(), weight)),
        Some((1, 700.0))
    );
    let other_lang = choices.get_or_resolve(1, text, Some("zh-Hans-CNabcdeg"), || {
        Some((FontId::from_index(2).expect("id"), 400.0))
    });
    assert_eq!(other_lang.map(|(font, _)| font.index()), Some(2));
}

#[test]
fn colliding_key_does_not_reuse_another_text() {
    let mut choices = FontChoices::default();
    let first = choices.get_or_resolve(1, "a", None, || {
        Some((FontId::from_index(0).expect("id"), 400.0))
    });
    assert_eq!(
        first.map(|(font, weight)| (font.index(), weight)),
        Some((0, 400.0))
    );
    let key = lookup_key(1, "b", None) | 1;
    let index = (key >> 1) as usize & (SLOTS - 1);
    let mut forged = EMPTY;
    forged.key = key;
    forged.font_key = 1;
    forged.text = pack_text(b"a");
    forged.lens = 1;
    forged.font = 0;
    forged.weight = 400.0;
    choices.slots[index] = forged;
    let second = choices.get_or_resolve(1, "b", None, || {
        Some((FontId::from_index(1).expect("id"), 700.0))
    });
    assert_eq!(
        second.map(|(font, weight)| (font.index(), weight)),
        Some((1, 700.0))
    );
}
