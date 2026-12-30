use super::*;

fn dictionary_bytes(name: &str) -> Vec<u8> {
    let file = format!("{name}.linebreak.bin");
    let candidates = [
        format!("packages/engine/public/fonts/{file}"),
        format!("../engine/public/fonts/{file}"),
    ];
    candidates
        .iter()
        .find_map(|path| std::fs::read(path).ok())
        .unwrap_or_else(|| panic!("dictionary {file} is missing"))
}

fn paragraph(seed: &str) -> String {
    seed.repeat(16) + " mixed latin text 123 456 "
}

fn segments(segmenter: &LineSegmenterBorrowed<'_>, text: &str) -> Vec<usize> {
    segmenter.segment_str(text).collect()
}

#[test]
fn registered_dictionaries_match_baked_and_rules_hold() {
    let bare = LineDictionaryProvider { fallback: false };
    let thai_text = paragraph("ภาษาไทยเป็นภาษาที่สวยงาม ");
    let thai_bare = LineSegmenter::try_new_dictionary_unstable(&bare, LineBreakOptions::default())
        .expect("bare segmenter");
    let thai_expected = LineSegmenter::new_dictionary(LineBreakOptions::default());
    assert_ne!(
        segments(&thai_bare.as_borrowed(), &thai_text),
        segments(&thai_expected, &thai_text),
        "without a dictionary Thai breaks must differ"
    );

    for (tag, seed) in [
        ("Thai", "ภาษาไทยเป็นภาษาที่สวยงาม "),
        ("Laoo", "ພາສາລາວງາມຫຼາຍ "),
        ("Khmr", "ភាសាខ្មែរស្រស់ស្អាត "),
        ("Mymr", "မြန်မာဘာသာစကားလှသည် "),
    ] {
        let text = paragraph(seed);
        assert!(text.chars().count() >= 200, "{tag} paragraph too short");
        assert!(register_line_dictionary(tag, dictionary_bytes(tag)));
        assert!(!register_line_dictionary(tag, dictionary_bytes(tag)));
        let from_file = LineSegmenter::try_new_dictionary_unstable(
            &LineDictionaryProvider { fallback: false },
            LineBreakOptions::default(),
        )
        .expect("file segmenter");
        let expected = LineSegmenter::new_dictionary(LineBreakOptions::default());
        assert_eq!(
            segments(&from_file.as_borrowed(), &text),
            segments(&expected, &text),
            "{tag} breaks"
        );
    }
    assert!(!register_line_dictionary("Latn", vec![1, 2, 3]));
    configured_breaks_match_dictionary_segmenter_for_six_scripts();
}

/// Registers dictionaries for the whole process, so it runs after the checks without them.
fn configured_breaks_match_dictionary_segmenter_for_six_scripts() {
    use crate::bidi_segment::{line_break_opportunities_configured, LineBreakConfig};

    let mut options = LineBreakOptions::default();
    options.strictness = Some(icu_segmenter::options::LineBreakStrictness::Normal);
    options.word_option = Some(icu_segmenter::options::LineBreakWordOption::Normal);
    for (tag, seed) in [
        ("Thai", "ภาษาไทยเป็นภาษาที่สวยงาม"),
        ("Laoo", "ພາສາລາວງາມຫຼາຍ"),
        ("Khmr", "ភាសាខ្មែរស្រស់ស្អាត"),
        ("Mymr", "မြန်မာဘာသာစကားလှသည်"),
    ] {
        register_line_dictionary(tag, dictionary_bytes(tag));
        let text = seed.repeat(4);
        let expected: Vec<u32> = LineSegmenter::new_dictionary(options)
            .segment_str(&text)
            .filter(|&offset| offset > 0 && offset < text.len())
            .map(|offset| offset as u32)
            .collect();
        let mut breaks = Vec::new();
        line_break_opportunities_configured(&text, false, LineBreakConfig::default(), &mut breaks);
        let offsets: Vec<u32> = breaks.iter().map(|item| item.byte_offset).collect();
        assert_eq!(offsets, expected, "{tag} breaks");
    }
    let locale = icu_locale_core::langid!("ja");
    options.content_locale = Some(&locale);
    let expected = LineSegmenter::new_dictionary(options);
    let cfg = LineBreakConfig {
        ja_zh_locale: true,
        ..LineBreakConfig::default()
    };
    for text in ["日本語の文章です。", "中文文本测试。"] {
        let expected: Vec<u32> = expected
            .segment_str(text)
            .filter(|&offset| offset > 0 && offset < text.len())
            .map(|offset| offset as u32)
            .collect();
        let mut breaks = Vec::new();
        line_break_opportunities_configured(text, false, cfg, &mut breaks);
        let offsets: Vec<u32> = breaks.iter().map(|item| item.byte_offset).collect();
        assert_eq!(offsets, expected, "{text:?} breaks");
    }
}
