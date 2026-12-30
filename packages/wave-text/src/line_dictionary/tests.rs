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
}
