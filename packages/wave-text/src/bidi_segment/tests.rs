use super::{
    apply_bidi_l1_to_line_levels, ascii_line_breaks, char_is_trivial_rtl, char_may_trigger_bidi,
    collapse_whitespace, collapse_whitespace_into, collapse_whitespace_into_ascii_flag,
    cyrillic_as_ascii, find_next_collapse_point, grapheme_boundaries, is_ascii_bytes,
    is_trivially_ltr, is_trivially_rtl, line_break_opportunities,
    line_break_opportunities_configured, line_break_opportunities_known_ascii, next_tab_stop,
    reset_trailing_line_ws_levels, resolve_bidi_runs, resolve_bidi_runs_into,
    resolve_bidi_runs_known_ascii, runs_from_levels_into, scan_collapse_point,
    segmented_line_breaks, splits_ltr_isolates, utf16_to_utf8_offset, utf8_to_utf16_offset,
    visual_reorder_levels, BidiRun, BreakOpportunity, LineBreakConfig, LineBreakStrictnessMode,
    OverflowWrap, WhiteSpaceMode, WordBreak,
};
use std::mem::size_of;
use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;

fn run(start: u32, end: u32, level: u8) -> BidiRun {
    BidiRun { start, end, level }
}

fn br(byte_offset: u32, mandatory: bool) -> BreakOpportunity {
    BreakOpportunity::new(byte_offset, mandatory)
}

#[test]
fn white_space_mode_predicates() {
    assert_eq!(WhiteSpaceMode::default(), WhiteSpaceMode::Normal);
    let cases = [
        (WhiteSpaceMode::Normal, true, false, true),
        (WhiteSpaceMode::Nowrap, true, false, false),
        (WhiteSpaceMode::Pre, false, true, false),
        (WhiteSpaceMode::PreWrap, false, true, true),
        (WhiteSpaceMode::PreLine, true, true, true),
        (WhiteSpaceMode::BreakSpaces, false, true, true),
    ];
    for (mode, collapses, preserves, wraps) in cases {
        assert_eq!(mode.collapses_spaces(), collapses, "{mode:?}");
        assert_eq!(mode.preserves_newlines(), preserves, "{mode:?}");
        assert_eq!(mode.allows_wrap(), wraps, "{mode:?}");
    }
}

#[test]
fn collapse_whitespace_modes() {
    let input = "  a \t  b\r\nc  ";
    let normal = collapse_whitespace(input, WhiteSpaceMode::Normal, true);
    assert_eq!(normal.text, "a b c ");
    assert_eq!(
        collapse_whitespace(input, WhiteSpaceMode::Normal, false).text,
        " a b c "
    );
    assert_eq!(
        collapse_whitespace(input, WhiteSpaceMode::Nowrap, true).text,
        "a b c "
    );
    assert_eq!(
        collapse_whitespace(input, WhiteSpaceMode::Pre, true).text,
        "  a \t  b\nc  "
    );
    assert_eq!(
        collapse_whitespace(input, WhiteSpaceMode::PreWrap, true).text,
        "  a \t  b\nc  "
    );
    assert_eq!(
        collapse_whitespace(input, WhiteSpaceMode::PreLine, true).text,
        "a b\nc "
    );
    assert_eq!(
        collapse_whitespace(input, WhiteSpaceMode::BreakSpaces, true).text,
        "  a \t  b\nc  "
    );
}

#[test]
fn form_feed_is_a_segment_break() {
    assert_eq!(
        collapse_whitespace("a\u{000C}b", WhiteSpaceMode::Normal, true).text,
        "a b"
    );
    assert_eq!(
        collapse_whitespace("a\u{000C}b", WhiteSpaceMode::PreLine, true).text,
        "a\nb"
    );
    assert_eq!(
        collapse_whitespace("a\u{000C}b", WhiteSpaceMode::Pre, true).text,
        "a\nb"
    );
    let mapped = collapse_whitespace("a\u{000C}b", WhiteSpaceMode::Pre, false);
    assert_eq!(mapped.source_map, vec![0, 1, 2]);
    let mut fast = String::new();
    let (bidi, ascii) =
        collapse_whitespace_into_ascii_flag("a\u{000C}b", WhiteSpaceMode::PreLine, true, &mut fast);
    assert_eq!(fast, "a\nb");
    assert!(!bidi);
    assert!(ascii);
    assert_eq!(
        find_next_collapse_point(b"ab\x0cde", 0),
        2,
        "form feed is a collapse point"
    );
}

#[test]
fn line_break_normalization_and_pre_line() {
    assert_eq!(
        collapse_whitespace("a\r\n\r\nb", WhiteSpaceMode::PreLine, false).text,
        "a\n\nb"
    );
    assert_eq!(
        collapse_whitespace("a\rb", WhiteSpaceMode::Normal, false).text,
        "a b"
    );
    assert_eq!(
        collapse_whitespace("a\r\nb", WhiteSpaceMode::Pre, false).text,
        "a\nb"
    );
}

#[test]
fn collapse_whitespace_into_matches_mapped_modes() {
    let modes = [
        WhiteSpaceMode::Normal,
        WhiteSpaceMode::Nowrap,
        WhiteSpaceMode::Pre,
        WhiteSpaceMode::PreWrap,
        WhiteSpaceMode::PreLine,
        WhiteSpaceMode::BreakSpaces,
    ];
    let inputs = [
        "",
        " ",
        "   ",
        "\t",
        "\t \t",
        "\n",
        "\r",
        "\r\n",
        "\n\n",
        "\r\n\r\n",
        "\u{000C}",
        "a\u{000C}b",
        "a \u{000C} b",
        "\u{000C}\u{000C}",
        "a",
        " a",
        "a ",
        " a ",
        "  a  b  ",
        "a  b",
        "a\tb",
        "a \t b",
        "a\nb",
        "a \n b",
        "a\r\nb",
        "a\rb",
        "a\r\n\r\nb",
        "a\rb\r\nc\n",
        "The quick brown fox jumps over the lazy dog",
        "The quick brown fox jumps over the lazy dog  ",
        "  The quick brown fox jumps over the lazy dog",
        "one two  three\tfour\nfive\r\nsix",
        "é",
        "é  x",
        "é x ",
        "café naïve",
        "é\t\u{a0} x",
        "a\u{a0}b",
        "a\u{2000}b",
        "a\u{a0}  \u{2000} b",
        "你好世界",
        "你好  世界",
        "你好\t世界\r\n",
        "emoji 👨‍👩‍👧 test",
        "\u{200E}\u{2066}\u{2069}",
        "\u{202E}\u{202C}",
        "a\u{200E} b",
        "\u{a0}",
        " \u{a0} ",
        "x\r",
        "\r x",
        "  \r\n  x  \r\n  ",
    ];
    for &input in &inputs {
        for mode in modes {
            for trim in [true, false] {
                let mut out = String::new();
                let bidi = collapse_whitespace_into(input, mode, trim, &mut out, None);
                let expected = collapse_reference(input, mode, trim);
                assert_eq!(out, expected, "{input:?} {mode:?} trim={trim}");
                assert_eq!(
                    bidi,
                    !expected.is_empty() && expected.chars().all(super::is_bidi_control),
                    "{input:?} {mode:?} trim={trim}"
                );
            }
        }
    }
}

fn collapse_reference(input: &str, mode: WhiteSpaceMode, trim: bool) -> String {
    if mode == WhiteSpaceMode::PreLine {
        return collapse_whitespace(input, mode, trim).text;
    }
    let mut padded = String::with_capacity(input.len() + 1);
    padded.push_str(input);
    padded.push('X');
    let mut text = collapse_whitespace(&padded, mode, trim).text;
    text.pop();
    text
}

#[test]
fn source_map_tracks_collapsed_bytes() {
    let out = collapse_whitespace("  a\r\n\tb", WhiteSpaceMode::Normal, true);
    assert_eq!(out.text, "a b");
    assert_eq!(out.source_map, vec![2, 3, 6]);
    assert_eq!(out.source_map.len(), out.text.len());

    let utf8 = collapse_whitespace("é  x", WhiteSpaceMode::Normal, false);
    assert_eq!(utf8.text, "é x");
    assert_eq!(utf8.source_map, vec![0, 1, 2, 4]);

    let pre = collapse_whitespace("a\r\nb", WhiteSpaceMode::Pre, false);
    assert_eq!(pre.text, "a\nb");
    assert_eq!(pre.source_map, vec![0, 1, 3]);
}

#[test]
fn bidi_control_only_detection() {
    let bidi = collapse_whitespace("\u{200E}\u{2066}\u{2069}", WhiteSpaceMode::Normal, false);
    assert_eq!(bidi.text, "\u{200E}\u{2066}\u{2069}");
    assert!(bidi.is_bidi_control_only);

    let explicit = collapse_whitespace("\u{202E}\u{202C}", WhiteSpaceMode::Pre, false);
    assert!(explicit.is_bidi_control_only);
    assert!(!collapse_whitespace("", WhiteSpaceMode::Normal, false).is_bidi_control_only);
    assert!(!collapse_whitespace("\u{200E} a", WhiteSpaceMode::Normal, false).is_bidi_control_only);
}

#[test]
fn bidi_runs_ascii_fast_path() {
    assert_eq!(resolve_bidi_runs("", false), Vec::new());
    assert_eq!(resolve_bidi_runs("hello world", false), vec![run(0, 11, 0)]);
    assert_eq!(resolve_bidi_runs("hello", true), vec![run(0, 5, 2)]);
}

#[test]
fn char_may_trigger_bidi_covers_every_rtl_and_control_class() {
    let mut missing = Vec::new();
    for code in 0..=0x10FFFFu32 {
        let Some(c) = char::from_u32(code) else {
            continue;
        };
        let triggers = matches!(
            bidi_class(c),
            BidiClass::R
                | BidiClass::AL
                | BidiClass::AN
                | BidiClass::RLE
                | BidiClass::LRE
                | BidiClass::RLO
                | BidiClass::LRO
                | BidiClass::RLI
                | BidiClass::LRI
                | BidiClass::FSI
                | BidiClass::PDF
                | BidiClass::PDI
        );
        if triggers && !char_may_trigger_bidi(c) {
            missing.push(c);
        }
    }
    assert!(missing.is_empty(), "uncovered scalars: {missing:?}");
}

#[test]
fn char_is_trivial_rtl_stays_within_strong_rtl_and_whitespace_classes() {
    for code in 0..=0x10FFFFu32 {
        let Some(c) = char::from_u32(code) else {
            continue;
        };
        if !char_is_trivial_rtl(c) {
            continue;
        }
        assert!(
            c == '*'
                || matches!(
                    bidi_class(c),
                    BidiClass::R | BidiClass::AL | BidiClass::WS | BidiClass::B | BidiClass::S
                ),
            "unexpected bidi class {:?} for {c:?}",
            bidi_class(c)
        );
    }
}

#[test]
fn trivially_rtl_matches_bidi_info_runs() {
    let reference = |text: &str| {
        let bidi = BidiInfo::new(text, Some(Level::rtl()));
        let mut runs = Vec::new();
        runs_from_levels_into(&bidi.levels, text.len(), &mut runs);
        runs
    };
    let samples = [
        ("مرحبا بالعالم", true),
        ("שלום עולם", true),
        ("مرحبا שלום", true),
        ("مرحبا\nשלום", true),
        ("*שלום* עולם*\n*שלום", true),
        ("مرحبا * 123", false),
        ("مرحبا 123", false),
        ("مرحبا ١٢٣", false),
        ("مرحبا ۱۲۳", false),
        ("مرحبا hello", false),
        ("مرحبا، عالم!", false),
    ];
    for (text, trivial) in samples {
        assert_eq!(is_trivially_rtl(text), trivial, "{text:?}");
        let expected = reference(text);
        assert_eq!(resolve_bidi_runs(text, true), expected, "{text:?}");
        let mut known = Vec::new();
        resolve_bidi_runs_known_ascii(text, true, text.is_ascii(), &mut known);
        assert_eq!(known, expected, "{text:?}");
    }
    for text in ["مرحبا بالعالم", "שלום עולם", "مرحبا שלום", "مرحبا\nשלום"]
    {
        assert_eq!(
            resolve_bidi_runs(text, true),
            vec![run(0, text.len() as u32, 1)],
            "{text:?}"
        );
    }
}

#[test]
fn trivially_ltr_matches_bidi_info_levels() {
    let samples = [
        "hello world",
        "123 456",
        "\u{a0}—–“”§…",
        "caf\u{e9} na\u{ef}ve",
        "你好世界",
        "emoji 👨‍👩‍👧\u{200d} test",
        "line\nbreak\n",
        "soft\u{ad}hyphen",
        "\u{2028}sep\u{2029}",
        "a\u{200e}b",
    ];
    for text in samples {
        assert!(is_trivially_ltr(text), "{text:?}");
        let bidi = BidiInfo::new(text, Some(Level::ltr()));
        assert!(
            bidi.levels.iter().all(|level| level.number() == 0),
            "{text:?}: {:?}",
            bidi.levels
        );
        let mut runs = Vec::new();
        resolve_bidi_runs_into(text, false, &mut runs);
        assert_eq!(runs, vec![run(0, text.len() as u32, 0)], "{text:?}");
    }
    for text in ["אבג", "مرحبا", "abc אבג", "\u{202e}abc", "\u{2066}abc"] {
        assert!(!is_trivially_ltr(text), "{text:?}");
    }
}

#[test]
fn bidi_runs_split_mixed_scripts() {
    let runs = resolve_bidi_runs("abc אבג def", false);
    assert_eq!(runs, vec![run(0, 4, 0), run(4, 10, 1), run(10, 14, 0)]);
    assert!(!runs[0].is_rtl());
    assert!(runs[1].is_rtl());

    let arabic = resolve_bidi_runs("مرحبا", false);
    assert_eq!(arabic, vec![run(0, 10, 1)]);
}

#[test]
fn visual_reorder_levels_l2() {
    assert_eq!(visual_reorder_levels(&[]), Vec::<usize>::new());
    assert_eq!(visual_reorder_levels(&[0, 0]), vec![0, 1]);
    assert_eq!(visual_reorder_levels(&[0, 1, 0]), vec![0, 1, 2]);
    assert_eq!(visual_reorder_levels(&[1, 2, 1]), vec![2, 1, 0]);
    assert_eq!(visual_reorder_levels(&[0, 1, 2, 1, 0]), vec![0, 3, 2, 1, 4]);

    let runs = resolve_bidi_runs("אבג abc דה", true);
    let levels: Vec<u8> = runs.iter().map(|run| run.level).collect();
    assert_eq!(levels, vec![1, 2, 1]);
    assert_eq!(visual_reorder_levels(&levels), vec![2, 1, 0]);
}

#[test]
fn tab_stop_character_and_length() {
    assert_eq!(next_tab_stop(0.0, 10.0, 4.0, false), 40.0);
    assert_eq!(next_tab_stop(40.0, 10.0, 4.0, false), 80.0);
    assert_eq!(next_tab_stop(41.0, 10.0, 4.0, false), 80.0);
    assert_eq!(next_tab_stop(0.0, 10.0, 40.0, true), 40.0);
    assert_eq!(next_tab_stop(40.0, 10.0, 40.0, true), 80.0);
    assert_eq!(next_tab_stop(12.5, 10.0, 40.0, true), 40.0);
}

#[test]
fn tab_stop_zero_and_tiny_sizes() {
    assert_eq!(next_tab_stop(5.0, 10.0, 0.0, false), 5.0);
    assert_eq!(next_tab_stop(5.0, 10.0, 0.0, true), 5.0);
    assert_eq!(next_tab_stop(5.0, 0.0, 4.0, false), 5.0);
    assert_eq!(next_tab_stop(0.0, 10.0, 1e-30, true), 1e-30);
    assert!(next_tab_stop(5.0, 10.0, 1e-30, false).is_finite());
    assert!(next_tab_stop(5.0, 10.0, 1e-30, true).is_finite());
    assert!(next_tab_stop(5.0, 10.0, 1e-6, true).is_finite());
}

#[test]
fn line_break_opportunities_uax14() {
    assert_eq!(line_break_opportunities(""), Vec::new());
    assert_eq!(line_break_opportunities("a"), Vec::new());
    assert_eq!(line_break_opportunities("hello world"), vec![br(6, false)]);
    let cjk = line_break_opportunities("你好世界");
    assert_eq!(
        cjk.iter().map(|item| item.byte_offset).collect::<Vec<_>>(),
        vec![3, 6, 9]
    );
    assert!(cjk.iter().all(|item| !item.mandatory));
    assert_eq!(line_break_opportunities("hello-world"), vec![br(6, false)]);
    assert_eq!(line_break_opportunities("one\ntwo"), vec![br(4, true)]);
    assert_eq!(
        line_break_opportunities("a\u{2028}b\u{2029}c"),
        vec![br(4, true), br(8, true)]
    );
}

fn scalar_collapse_point(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut k = start;
    while k < len {
        let b = bytes[k];
        if matches!(b, b'\t' | b'\n' | b'\r' | 0x0c) {
            return k;
        }
        let next_is_space =
            k + 1 == len || matches!(bytes[k + 1], b' ' | b'\t' | b'\n' | b'\r' | 0x0c);
        if b == b' ' && next_is_space {
            return k;
        }
        k += 1;
    }
    len
}

#[test]
fn scanner_helpers_match_scalar_reference_at_boundaries() {
    let lengths = [0usize, 1, 7, 8, 9, 15, 16, 17, 23, 24, 25, 31, 32, 33];
    for len in lengths {
        let mut bytes = vec![b'a'; len];
        for start in 0..=len {
            assert_eq!(
                find_next_collapse_point(&bytes, start),
                scalar_collapse_point(&bytes, start),
                "collapse len={len} start={start}"
            );
        }
        for pos in 0..len {
            for &needle in b" \t\n\r\x0c" {
                bytes[pos] = needle;
                for start in 0..=len {
                    assert_eq!(
                        find_next_collapse_point(&bytes, start),
                        scalar_collapse_point(&bytes, start),
                        "collapse len={len} pos={pos} start={start}"
                    );
                }
                bytes[pos] = b'a';
            }
        }
    }
}

#[test]
fn scan_collapse_point_matches_scalar_at_every_offset() {
    let pairs: &[&[u8]] = &[
        b" ", b"  ", b" \n", b" \t", b" \r", b"\t", b"\n", b"\r", b"\x0c", b" \x0c",
    ];
    for offset in 0..34usize {
        for pair in pairs {
            let mut bytes = vec![b'a'; 40];
            bytes[offset..offset + pair.len()].copy_from_slice(pair);
            for start in 0..=offset + pair.len() {
                assert_eq!(
                    scan_collapse_point(&bytes, start),
                    scalar_collapse_point(&bytes, start),
                    "offset={offset} pair={pair:?} start={start}"
                );
            }
        }
    }
    for len in 0..=33usize {
        let mut trailing = vec![b'a'; len];
        if len > 0 {
            trailing[len - 1] = b' ';
        }
        for start in 0..=len {
            assert_eq!(
                scan_collapse_point(&trailing, start),
                scalar_collapse_point(&trailing, start),
                "trailing len={len} start={start}"
            );
        }
    }
    for offset in 0..34usize {
        let mut bytes = vec![b'a'; 34];
        bytes[offset] = 0xC3;
        for start in 0..=bytes.len() {
            assert_eq!(
                scan_collapse_point(&bytes, start),
                scalar_collapse_point(&bytes, start),
                "non-ascii offset={offset} start={start}"
            );
        }
    }
}

#[test]
fn ascii_scan_matches_reference_at_every_offset() {
    assert!(is_ascii_bytes(b""));
    assert!(is_ascii_bytes(b"hello world, ascii only"));
    assert!(!is_ascii_bytes(b"caf\xC3\xA9"));
    for len in 0..=33usize {
        let bytes = vec![b'a'; len];
        assert!(is_ascii_bytes(&bytes), "len={len}");
        for offset in 0..=len {
            let mut with = bytes.clone();
            with.insert(offset, 0xC3);
            assert!(!is_ascii_bytes(&with), "len={len} offset={offset}");
        }
        for offset in 0..len {
            let mut with = bytes.clone();
            with[offset] = 0x80;
            assert!(!is_ascii_bytes(&with), "len={len} offset={offset}");
        }
    }
    for offset in 0..34usize {
        let mut input = "a".repeat(40);
        input.insert(offset, 'é');
        let mut out = String::new();
        let (_, ascii) =
            collapse_whitespace_into_ascii_flag(&input, WhiteSpaceMode::Normal, false, &mut out);
        assert!(!ascii, "offset={offset}");
        assert_eq!(out, input, "offset={offset}");
    }
}

#[test]
fn collapse_point_ignores_lone_space_before_punctuation() {
    for pattern in [" !", " !!!", " a!"] {
        for len in [8usize, 16, 17, 24, 32, 33] {
            for pos in 0..=len {
                let mut bytes = vec![b'a'; len + pattern.len()];
                bytes[pos..pos + pattern.len()].copy_from_slice(pattern.as_bytes());
                for start in 0..=bytes.len() {
                    assert_eq!(
                        find_next_collapse_point(&bytes, start),
                        scalar_collapse_point(&bytes, start),
                        "len={len} pattern={pattern:?} pos={pos} start={start}"
                    );
                }
            }
        }
    }
}

#[test]
fn collapse_point_matches_scalar_across_chunk_boundaries() {
    let pairs = ["  ", " \t", " \n", " \r", "\r\n", " \x0c", "\x0c"];
    for len in [16usize, 17, 24, 32, 33, 48] {
        for pair in pairs {
            for pos in 0..=len {
                let mut bytes = vec![b'a'; len + pair.len()];
                bytes[pos..pos + pair.len()].copy_from_slice(pair.as_bytes());
                assert_eq!(
                    find_next_collapse_point(&bytes, 0),
                    scalar_collapse_point(&bytes, 0),
                    "len={len} pair={pair:?} pos={pos}"
                );
                if pos > 0 {
                    let start = pos - 1;
                    assert_eq!(
                        find_next_collapse_point(&bytes, start),
                        scalar_collapse_point(&bytes, start),
                        "len={len} pair={pair:?} pos={pos} start={start}"
                    );
                }
            }
        }
        let mut trailing = vec![b'a'; len];
        trailing[len - 1] = b' ';
        assert_eq!(
            find_next_collapse_point(&trailing, 0),
            scalar_collapse_point(&trailing, 0),
            "trailing len={len}"
        );
    }
}

fn naive_collapse_reference(input: &str, mode: WhiteSpaceMode, trim: bool) -> String {
    let mut out = String::new();
    let mut pending = false;
    let mut suppress_line_start = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        let ch = if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            '\n'
        } else if ch == '\u{000C}' {
            '\n'
        } else {
            ch
        };
        if ch == '\n' && mode.preserves_newlines() {
            pending = false;
            out.push('\n');
            suppress_line_start = true;
            continue;
        }
        if matches!(ch, ' ' | '\t' | '\n') {
            if !suppress_line_start {
                pending = true;
            }
            continue;
        }
        suppress_line_start = false;
        if pending && !(trim && out.is_empty()) {
            out.push(' ');
        }
        pending = false;
        out.push(ch);
    }
    if pending && !(trim && out.is_empty()) {
        out.push(' ');
    }
    out
}

fn assert_collapse_matches_naive(input: &str, mode: WhiteSpaceMode, trim: bool) {
    let expected = naive_collapse_reference(input, mode, trim);
    let mut out = String::new();
    collapse_whitespace_into(input, mode, trim, &mut out, None);
    assert_eq!(out, expected, "input={input:?} mode={mode:?} trim={trim}");
    let mapped = if mode == WhiteSpaceMode::PreLine {
        collapse_whitespace(input, mode, trim).text
    } else {
        let mut padded = String::with_capacity(input.len() + 1);
        padded.push_str(input);
        padded.push('X');
        let mut mapped = collapse_whitespace(&padded, mode, trim).text;
        mapped.pop();
        mapped
    };
    assert_eq!(
        mapped, expected,
        "mapped input={input:?} mode={mode:?} trim={trim}"
    );
}

#[test]
fn collapse_no_map_matches_naive_reference_across_chunk_boundaries() {
    let modes = [
        WhiteSpaceMode::Normal,
        WhiteSpaceMode::Nowrap,
        WhiteSpaceMode::PreLine,
    ];
    let fixed_inputs = [
        "",
        " ",
        "   ",
        "a",
        " a",
        "a ",
        "  a  b  ",
        "a  b",
        "a\tb",
        "a \t b",
        "a\nb",
        "a \n b",
        "a\r\nb",
        "a\rb",
        "a\r\n\r\nb",
        "\u{e9}",
        "\u{e9}  x",
        "caf\u{e9} na\u{ef}ve",
        "\u{4f60}\u{597d}  \u{4e16}\u{754c}",
        "emoji \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} test",
        "The quick brown fox jumps over the lazy dog while the calm river carries \
             boats past green hills and sunny fields.",
    ];
    let long_clean = fixed_inputs[fixed_inputs.len() - 1];
    assert!(long_clean.len() > 100);
    assert_eq!(
        find_next_collapse_point(long_clean.as_bytes(), 0),
        long_clean.len()
    );
    let gaps = [
        "  ", " \t", " \n", " \r", "\r\n", "\t\t", " \t ", " \x0c", "\x0c",
    ];
    for mode in modes {
        for trim in [true, false] {
            for &input in &fixed_inputs {
                assert_collapse_matches_naive(input, mode, trim);
            }
            for pos in 0..=40 {
                for gap in gaps {
                    let input = format!("{}{}{}", "a".repeat(pos), gap, "b".repeat(40));
                    assert_collapse_matches_naive(&input, mode, trim);
                }
                let utf8 = format!("{}{}{}", "\u{e9}".repeat(pos), "  ", "b".repeat(20));
                assert_collapse_matches_naive(&utf8, mode, trim);
            }
            let spaced_utf8 = " \u{4f60}\u{597d} \t \u{4e16}\u{754c} ";
            for &input in &[" ", "  ", " a ", "\u{e9}  x ", spaced_utf8] {
                assert_collapse_matches_naive(input, mode, trim);
            }
        }
    }
}

#[test]
fn collapse_and_ascii_breaks_match_scalar_reference_at_boundaries() {
    let pattern = "a b\tc\nd\r\n  e-(f<g+h.i,j:k;l=m>n?o[p\\q]r|s}t~u  v-&w->x-<y-|z-<";
    assert!(pattern.len() > 33);
    let modes = [
        WhiteSpaceMode::Normal,
        WhiteSpaceMode::Nowrap,
        WhiteSpaceMode::Pre,
        WhiteSpaceMode::PreWrap,
        WhiteSpaceMode::PreLine,
        WhiteSpaceMode::BreakSpaces,
    ];
    for end in 0..=pattern.len() {
        let input = &pattern[..end];
        for mode in modes {
            for trim in [true, false] {
                let mut out = String::new();
                let bidi = collapse_whitespace_into(input, mode, trim, &mut out, None);
                let expected = collapse_reference(input, mode, trim);
                assert_eq!(out, expected, "{input:?} {mode:?} trim={trim}");
                assert_eq!(bidi, is_bidi_only(&expected));
                let mut flag_out = String::new();
                let (flag_bidi, is_ascii) =
                    collapse_whitespace_into_ascii_flag(input, mode, trim, &mut flag_out);
                assert_eq!(flag_out, expected);
                assert_eq!(flag_bidi, is_bidi_only(&expected));
                assert_eq!(is_ascii, expected.is_ascii());
            }
        }
        let expected_breaks = scalar_ascii_line_breaks(input.as_bytes());
        let mut breaks = Vec::new();
        ascii_line_breaks(input.as_bytes(), &mut breaks);
        assert_eq!(breaks, expected_breaks, "{input:?}");
        assert_eq!(
            line_break_opportunities(input),
            expected_breaks,
            "{input:?}"
        );
    }
    for input in ["", "a", "a ", "a-", "a-b", "a  b", "a\tb", "a\nb", "  \t\n"] {
        assert_eq!(
            line_break_opportunities(input),
            scalar_ascii_line_breaks(input.as_bytes())
        );
    }
    let lengths = [0usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33];
    for len in lengths {
        for pos in 0..len {
            for &needle in b" \t\n\r-?([{<" {
                let mut bytes = vec![b'a'; len];
                bytes[pos] = needle;
                let input = std::str::from_utf8(&bytes).expect("ascii probe");
                let expected_breaks = scalar_ascii_line_breaks(&bytes);
                let mut breaks = Vec::new();
                ascii_line_breaks(&bytes, &mut breaks);
                assert_eq!(breaks, expected_breaks, "{input:?}");
                let mut out = String::new();
                collapse_whitespace_into(input, WhiteSpaceMode::Normal, true, &mut out, None);
                let expected = collapse_reference(input, WhiteSpaceMode::Normal, true);
                assert_eq!(out, expected, "{input:?}");
            }
        }
    }
    for input in ["\u{e9} x", "\u{4f60}\u{597d}  \u{4e16}\u{754c}", "\u{a0}"] {
        let mut out = String::new();
        let (flag_bidi, is_ascii) =
            collapse_whitespace_into_ascii_flag(input, WhiteSpaceMode::Normal, true, &mut out);
        assert_eq!(out, collapse_reference(input, WhiteSpaceMode::Normal, true));
        assert_eq!(flag_bidi, is_bidi_only(&out));
        assert!(!is_ascii, "{input:?}");
    }
}

fn is_bidi_only(text: &str) -> bool {
    !text.is_empty() && text.chars().all(super::is_bidi_control)
}

/// The browser ASCII break rule as a plain loop over byte pairs, independent of the table,
/// SIMD scan and step helpers the engine uses.
fn scalar_ascii_line_breaks(bytes: &[u8]) -> Vec<BreakOpportunity> {
    let mut out = Vec::new();
    for at in 1..bytes.len() {
        let prev = bytes[at - 1];
        let next = bytes[at];
        let offset = at as u32;
        if prev == b'\n' || (prev == b'\r' && next != b'\n') {
            out.push(BreakOpportunity::new(offset, true));
            continue;
        }
        let next_is_space = matches!(next, b' ' | b'\t' | b'\n' | b'\r');
        if prev == b' ' || prev == b'\t' {
            if !next_is_space {
                out.push(BreakOpportunity::new(offset, false));
            }
            continue;
        }
        if next_is_space {
            continue;
        }
        if prev == b'-' {
            let before = if at >= 2 { bytes[at - 2] } else { 0 };
            let allowed = if next.is_ascii_digit() {
                before.is_ascii_alphanumeric()
            } else {
                !matches!(
                    next,
                    b'!' | b'$' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}'
                )
            };
            if allowed {
                out.push(BreakOpportunity::new(offset, false));
            }
            continue;
        }
        if prev == b'?' {
            if !matches!(
                next,
                b'!' | b'"' | b'\'' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}'
            ) {
                out.push(BreakOpportunity::new(offset, false));
            }
            continue;
        }
        let before_open = matches!(
            prev,
            b'!' | b'"'
                | b'#'
                | b'%'
                | b'&'
                | b')'
                | b'*'
                | b'+'
                | b','
                | b'.'
                | b':'
                | b';'
                | b'='
                | b'>'
                | b'\\'
                | b']'
                | b'|'
                | b'}'
                | b'~'
        );
        if before_open && matches!(next, b'(' | b'<' | b'[' | b'{') {
            out.push(BreakOpportunity::new(offset, false));
        }
    }
    out
}

#[test]
fn known_ascii_variants_match_auto_detection() {
    let samples = [
        "",
        "hello world",
        "a\tb\nc-d",
        "你好世界",
        "abc אבג",
        "emoji 👨‍👩‍👧 test",
    ];
    for text in samples {
        let is_ascii = text.is_ascii();
        let flags: &[bool] = if is_ascii { &[true, false] } else { &[false] };
        for base_rtl in [false, true] {
            let expected = resolve_bidi_runs(text, base_rtl);
            for &flag in flags {
                let mut runs = Vec::new();
                resolve_bidi_runs_known_ascii(text, base_rtl, flag, &mut runs);
                assert_eq!(runs, expected, "{text:?} base_rtl={base_rtl} flag={flag}");
            }
        }
        let expected_breaks = line_break_opportunities(text);
        for &flag in flags {
            let mut breaks = Vec::new();
            line_break_opportunities_known_ascii(text, flag, &mut breaks);
            assert_eq!(breaks, expected_breaks, "{text:?} flag={flag}");
        }
    }
}

#[test]
fn grapheme_boundaries_uax29() {
    assert_eq!(grapheme_boundaries(""), vec![0]);
    assert_eq!(grapheme_boundaries("abc"), vec![0, 1, 2, 3]);
    assert_eq!(grapheme_boundaries("a\r\nb"), vec![0, 1, 3, 4]);
    assert_eq!(grapheme_boundaries("a\u{0301}b"), vec![0, 3, 4]);
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    assert_eq!(grapheme_boundaries(family), vec![0, 25]);
    assert_eq!(
        grapheme_boundaries("👨\u{200D}👩\u{200D}👧\u{200D}👦x"),
        vec![0, 25, 26]
    );
}

#[test]
fn edge_grapheme_returns_whole_clusters() {
    use super::edge_grapheme;
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let text = format!("{family}ae\u{0301}");
    assert_eq!(edge_grapheme(&text, true), family);
    assert_eq!(edge_grapheme(&text, false), "e\u{0301}");
    assert_eq!(edge_grapheme("ab", true), "a");
    assert_eq!(edge_grapheme("ab", false), "b");
    assert_eq!(edge_grapheme("a", false), "a");
    assert_eq!(edge_grapheme("e\u{0301}", true), "e\u{0301}");
    assert_eq!(edge_grapheme("", true), "");
}

#[test]
fn pre_line_collapses_spaces_adjacent_to_newlines() {
    let cases = [
        ("a \n b", "a\nb"),
        ("a\n b", "a\nb"),
        ("a \nb", "a\nb"),
        ("  a  \n  b  ", "a\nb "),
    ];
    for (input, expected) in cases {
        let mapped = collapse_whitespace(input, WhiteSpaceMode::PreLine, true);
        assert_eq!(mapped.text, expected, "mapped {input:?}");
        let mut fast = String::new();
        collapse_whitespace_into_ascii_flag(input, WhiteSpaceMode::PreLine, true, &mut fast);
        assert_eq!(fast, expected, "fast {input:?}");
    }
    let prewrap = collapse_whitespace("a \n b", WhiteSpaceMode::PreWrap, true);
    assert_eq!(prewrap.text, "a \n b");
    let mut prewrap_fast = String::new();
    collapse_whitespace_into_ascii_flag("a \n b", WhiteSpaceMode::PreWrap, true, &mut prewrap_fast);
    assert_eq!(prewrap_fast, "a \n b");
}

#[test]
fn pre_line_preserves_trailing_space_for_inline_continuation() {
    let mapped = collapse_whitespace("a ", WhiteSpaceMode::PreLine, true);
    assert_eq!(mapped.text, "a ");
    let mut fast = String::new();
    collapse_whitespace_into_ascii_flag("a ", WhiteSpaceMode::PreLine, true, &mut fast);
    assert_eq!(fast, "a ");
    assert_eq!(
        collapse_whitespace("a \n", WhiteSpaceMode::PreLine, true).text,
        "a\n"
    );
    let mut fast_newline = String::new();
    collapse_whitespace_into_ascii_flag("a \n", WhiteSpaceMode::PreLine, true, &mut fast_newline);
    assert_eq!(fast_newline, "a\n");
    let mut out = String::from("X");
    collapse_whitespace_into(" a", WhiteSpaceMode::PreLine, true, &mut out, None);
    assert_eq!(out, "Xa");
}

#[test]
fn ascii_question_and_hyphen_break_rules() {
    assert_eq!(line_break_opportunities("What?!"), Vec::new());
    assert_eq!(line_break_opportunities("aaa?)"), Vec::new());
    assert_eq!(line_break_opportunities("aaa?."), Vec::new());
    assert_eq!(line_break_opportunities("aaa?/"), Vec::new());
    assert_eq!(line_break_opportunities("aaa?\""), Vec::new());
    assert_eq!(line_break_opportunities("aaa?b"), vec![br(4, false)]);
    assert_eq!(line_break_opportunities("aaa-("), vec![br(4, false)]);
    assert_eq!(line_break_opportunities("aaa-["), vec![br(4, false)]);
    assert_eq!(line_break_opportunities("aaa-+"), vec![br(4, false)]);
    assert_eq!(line_break_opportunities("aaa-\""), vec![br(4, false)]);
    assert_eq!(line_break_opportunities("aaa-)"), Vec::new());
    assert_eq!(line_break_opportunities("aaa-,"), Vec::new());
}

#[test]
fn ascii_hyphen_and_opening_punctuation_break_rules() {
    let hyphen_cases = [
        "aaa->bbb",
        "aaa-<bbb",
        "aaa-&bbb",
        "aaa-|bbb",
        "aaa-%bbb",
        "aaa-#bbb",
        "aaa-@bbb",
        "aaa-_bbb",
        "aaa-~bbb",
        "aaa-`bbb",
        "aaa-\\bbb",
        "aaa-^bbb",
    ];
    for text in hyphen_cases {
        assert_eq!(
            line_break_opportunities(text),
            scalar_ascii_line_breaks(text.as_bytes()),
            "{text:?}"
        );
    }
    let opening_cases = [
        "aaa=(bbb",
        "aaa+(bbb",
        "aaa.(bbb",
        "aaa,(bbb",
        "aaa:(bbb",
        "aaa!(bbb",
        "aaa!<bbb",
        "aaa![bbb",
        "aaa!{bbb",
        "aaa)(bbb",
        "aaa*(bbb",
        "aaa;(bbb",
        "aaa>(bbb",
        "aaa](bbb",
        "aaa}(bbb",
        "aaa~(bbb",
        "aaa\\(bbb",
        "aaa|(bbb",
        "aaa-(bbb",
        "aaa?<bbb",
        "aaa?[bbb",
    ];
    for text in opening_cases {
        assert_eq!(
            line_break_opportunities(text),
            scalar_ascii_line_breaks(text.as_bytes()),
            "{text:?}"
        );
    }
    assert_eq!(line_break_opportunities("aaa?.(bbb"), vec![br(5, false)]);
    for text in [
        "aaa=bbb", "aaa/(bbb", "aaa_(bbb", "aaa(bbb", "aaa((bbb", "aaa/<bbb",
    ] {
        assert_eq!(
            line_break_opportunities(text),
            scalar_ascii_line_breaks(text.as_bytes()),
            "{text:?}"
        );
    }
}

#[test]
fn ascii_opening_punctuation_breaks_match_scalar_across_chunk_boundaries() {
    let pairs = [
        "=(", "+(", ".(", ",(", ":(", ";(", "!(", ")(", "*(", ">(", "](", "}(", "~(", "\\(", "|(",
        "?<", "?[", "->", "-<", "-&", "-|", "-(", "~[", "&{", "<{", "/(",
    ];
    for len in [16usize, 17, 24, 32, 33] {
        for pair in pairs {
            for pos in 0..=len {
                let mut bytes = vec![b'a'; len + pair.len()];
                bytes[pos..pos + pair.len()].copy_from_slice(pair.as_bytes());
                let input = std::str::from_utf8(&bytes).expect("ascii");
                let expected = scalar_ascii_line_breaks(&bytes);
                let mut breaks = Vec::new();
                ascii_line_breaks(&bytes, &mut breaks);
                assert_eq!(breaks, expected, "{input:?}");
                assert_eq!(line_break_opportunities(input), expected, "{input:?}");
            }
        }
    }
}

#[test]
fn ja_zh_locale_allows_wave_dash_and_middle_dot_breaks() {
    for strictness in [
        LineBreakStrictnessMode::Normal,
        LineBreakStrictnessMode::Loose,
    ] {
        let cfg = LineBreakConfig {
            line_break: strictness,
            ja_zh_locale: true,
            ..LineBreakConfig::default()
        };
        let mut breaks = Vec::new();
        line_break_opportunities_configured("\u{3042}\u{301c}\u{3044}", false, cfg, &mut breaks);
        assert!(
            breaks.iter().any(|item| item.byte_offset == 3),
            "{strictness:?} wave dash breaks={breaks:?}"
        );
    }
    let loose = LineBreakConfig {
        line_break: LineBreakStrictnessMode::Loose,
        ja_zh_locale: true,
        ..LineBreakConfig::default()
    };
    let mut breaks = Vec::new();
    line_break_opportunities_configured("\u{3042}\u{30fb}\u{3044}", false, loose, &mut breaks);
    assert!(
        breaks.iter().any(|item| item.byte_offset == 3),
        "loose middle dot breaks={breaks:?}"
    );
}

#[test]
fn configured_ascii_line_breaks_cover_hyphens_questions_and_cr() {
    assert_eq!(line_break_opportunities("aaa-111"), vec![br(4, false)]);
    assert_eq!(
        line_break_opportunities("aaa--bbb"),
        vec![br(4, false), br(5, false)]
    );
    assert_eq!(line_break_opportunities("aaa?bbb"), vec![br(4, false)]);
    assert_eq!(line_break_opportunities("a\rb"), vec![br(2, true)]);
    let mut breaks = Vec::new();
    let cfg = LineBreakConfig {
        white_space: WhiteSpaceMode::BreakSpaces,
        ..LineBreakConfig::default()
    };
    line_break_opportunities_configured("a  b", true, cfg, &mut breaks);
    assert_eq!(breaks, vec![br(2, false), br(3, false)]);
}

#[test]
fn configured_cjk_strictness_word_break_and_overflow_wrap() {
    assert_eq!(line_break_opportunities("あぁ"), vec![br(3, false)]);
    let strict = LineBreakConfig {
        line_break: LineBreakStrictnessMode::Strict,
        ..LineBreakConfig::default()
    };
    let mut breaks = Vec::new();
    line_break_opportunities_configured("あぁ", false, strict, &mut breaks);
    assert!(breaks.is_empty(), "strict breaks: {breaks:?}");

    let break_all = LineBreakConfig {
        word_break: WordBreak::BreakAll,
        ..LineBreakConfig::default()
    };
    line_break_opportunities_configured("aaaaabbbbb", true, break_all, &mut breaks);
    assert_eq!(
        breaks,
        (1..10).map(|offset| br(offset, false)).collect::<Vec<_>>()
    );
    let anywhere = LineBreakConfig {
        overflow_wrap: OverflowWrap::Anywhere,
        ..LineBreakConfig::default()
    };
    line_break_opportunities_configured("aaaaabbbbb", true, anywhere, &mut breaks);
    assert!(breaks.is_empty(), "anywhere breaks: {breaks:?}");
    line_break_opportunities_configured("ab-cd", true, anywhere, &mut breaks);
    assert_eq!(breaks, vec![br(3, false)]);

    let keep_all = LineBreakConfig {
        word_break: WordBreak::KeepAll,
        ..LineBreakConfig::default()
    };
    line_break_opportunities_configured("你好世界", false, keep_all, &mut breaks);
    assert!(breaks.is_empty(), "keep-all breaks: {breaks:?}");
}

#[test]
fn break_all_respects_punctuation_and_keeps_letters_breakable() {
    let break_all = LineBreakConfig {
        word_break: WordBreak::BreakAll,
        ..LineBreakConfig::default()
    };
    let breaks = |text: &str| {
        let mut out = Vec::new();
        line_break_opportunities_configured(text, text.is_ascii(), break_all, &mut out);
        out
    };
    assert_eq!(breaks("a!b"), vec![br(2, false)]);
    assert_eq!(breaks("(a)"), Vec::new());
    assert_eq!(breaks("abc"), vec![br(1, false), br(2, false)]);
}

#[test]
fn quote_before_opening_punctuation_allows_break() {
    for text in ["aa\"(bb", "aa\"[bb", "aa\"{bb", "aa\"<bb"] {
        assert_eq!(
            line_break_opportunities(text),
            scalar_ascii_line_breaks(text.as_bytes()),
            "{text:?}"
        );
    }
}

#[test]
fn hyphen_before_digit_requires_alphanumeric_context() {
    assert_eq!(line_break_opportunities("-9"), Vec::new());
    assert_eq!(line_break_opportunities("(-9)"), Vec::new());
    assert_eq!(line_break_opportunities("a -9"), vec![br(2, false)]);
    assert_eq!(line_break_opportunities("a1-9"), vec![br(3, false)]);
    assert_eq!(
        line_break_opportunities("2024-01-15"),
        vec![br(5, false), br(8, false)]
    );
    assert_eq!(line_break_opportunities("a|b/c!d}e+f"), Vec::new());
}

#[test]
fn hyphens_after_hebrew_letters_break_like_in_browsers() {
    let breaks_after_sign = |sign: char, next: &str| {
        let text = format!("\u{05D0}\u{05D1}{sign}{next}");
        let at = super::saturating_u32(4 + sign.len_utf8());
        line_break_opportunities(&text)
            .iter()
            .any(|item| item.byte_offset == at)
    };
    for sign in ['-', '\u{05BE}', '\u{2010}', '\u{2013}'] {
        assert!(breaks_after_sign(sign, "\u{05D3}\u{05D4}"), "{sign:?}");
        assert!(!breaks_after_sign(sign, "12"), "{sign:?}");
        assert!(!breaks_after_sign(sign, "\u{0436}\u{0436}"), "{sign:?}");
    }
    for sign in ['\u{00AD}', '\u{2003}'] {
        for next in ["\u{05D3}\u{05D4}", "ab", "12", "\u{0436}\u{0436}"] {
            assert!(breaks_after_sign(sign, next), "{sign:?} {next}");
        }
    }
    assert!(!breaks_after_sign('/', "\u{05D3}\u{05D4}"));
    assert!(!breaks_after_sign('.', "\u{05D3}\u{05D4}"));
    let marked = line_break_opportunities("\u{05D0}\u{05BC}-\u{05D3}");
    assert_eq!(marked, vec![br(5, false)]);
    let soft = line_break_opportunities("\u{05D0}\u{00AD}\u{05D3}");
    assert!(soft
        .iter()
        .any(|item| item.byte_offset == 4 && item.soft_hyphen));
}

#[test]
fn soft_hyphen_marks_following_break_opportunity() {
    assert!(size_of::<BreakOpportunity>() <= 8);
    let text = "aaa\u{00AD}bbb";
    let breaks = line_break_opportunities(text);
    let after_shy = breaks
        .iter()
        .find(|item| item.byte_offset == 5)
        .expect("break after soft hyphen");
    assert!(after_shy.soft_hyphen);
    assert!(!after_shy.mandatory);
    let normal = line_break_opportunities("aaa bbb");
    assert!(!normal.is_empty());
    assert!(normal.iter().all(|item| !item.soft_hyphen));
    assert_eq!(normal, vec![br(4, false)]);
}

#[test]
fn bidi_l1_resets_rtl_trailing_spaces_to_paragraph_level() {
    let text = "مرحبا hello   ";
    let ranges = [(0, 10), (10, 11), (11, 16), (16, 19)];
    let mut levels = vec![1u8, 2, 2, 2];
    reset_trailing_line_ws_levels(text, true, &ranges, &mut levels);
    assert_eq!(levels, vec![1, 2, 2, 1]);
    let boundaries = [0usize, 10, 11, 16, 19];
    let mut boundary_levels = vec![1u8, 2, 2, 2];
    apply_bidi_l1_to_line_levels(text, true, &boundaries, &mut boundary_levels);
    assert_eq!(boundary_levels, levels);
    let starts = [0usize, 10, 11, 16];
    let mut start_levels = vec![1u8, 2, 2, 2];
    apply_bidi_l1_to_line_levels(text, true, &starts, &mut start_levels);
    assert_eq!(start_levels, levels);
}

#[test]
fn bidi_l1_resets_ltr_trailing_spaces_to_paragraph_level() {
    let text = "hello مرحبا   ";
    let ranges = [(0, 5), (5, 6), (6, 16), (16, 19)];
    let mut levels = vec![0u8, 1, 1, 1];
    reset_trailing_line_ws_levels(text, false, &ranges, &mut levels);
    assert_eq!(levels, vec![0, 1, 1, 0]);
}

#[test]
fn bidi_l1_keeps_interior_spaces_and_resets_separators() {
    let text = "hello world";
    let ranges = [(0, 5), (5, 6), (6, 11)];
    let mut levels = vec![2u8, 2, 2];
    reset_trailing_line_ws_levels(text, true, &ranges, &mut levels);
    assert_eq!(levels, vec![2, 2, 2]);
    let text = "ab \tcd\nef";
    let ranges = [(0, 2), (2, 3), (3, 4), (4, 6), (6, 7), (7, 9)];
    let mut levels = vec![2u8, 2, 2, 2, 2, 2];
    reset_trailing_line_ws_levels(text, true, &ranges, &mut levels);
    assert_eq!(levels, vec![2, 1, 1, 2, 1, 2]);
}

#[test]
fn utf8_and_utf16_offsets_round_trip() {
    let text = "a\u{e9}\u{1f600}b";
    assert_eq!(utf8_to_utf16_offset(text, 0), 0);
    assert_eq!(utf8_to_utf16_offset(text, 1), 1);
    assert_eq!(utf8_to_utf16_offset(text, 3), 2);
    assert_eq!(utf8_to_utf16_offset(text, 7), 4);
    assert_eq!(utf8_to_utf16_offset(text, 8), 5);
    assert_eq!(utf8_to_utf16_offset(text, 100), 5);
    assert_eq!(utf8_to_utf16_offset(text, 2), 1);
    assert_eq!(utf16_to_utf8_offset(text, 0), 0);
    assert_eq!(utf16_to_utf8_offset(text, 1), 1);
    assert_eq!(utf16_to_utf8_offset(text, 2), 3);
    assert_eq!(utf16_to_utf8_offset(text, 3), 3);
    assert_eq!(utf16_to_utf8_offset(text, 4), 7);
    assert_eq!(utf16_to_utf8_offset(text, 5), 8);
    assert_eq!(utf16_to_utf8_offset(text, 99), 8);
    for (byte, _) in text.char_indices() {
        let utf16 = utf8_to_utf16_offset(text, byte);
        assert_eq!(utf16_to_utf8_offset(text, utf16), byte);
    }
}

#[test]
fn ltr_isolate_fast_path_matches_slow_path() {
    let slow = |text: &str| {
        let mut runs = Vec::new();
        super::resolve_bidi_slow(text, false, &mut runs);
        runs
    };
    let samples = [
        "a\u{2066}b\u{2069}c",
        "\u{2066}abc\u{2069}",
        "abc\u{2066}def\u{2069}",
        "\u{2066}\u{2069}",
        "a\u{2066}\u{2069}b",
        "\u{2066}\u{2069}\u{2066}\u{2069}",
        "x\u{2066}1 (2) [3]\u{2069}y",
        "\u{2066} (1) \u{2069}",
        "\u{2066}12 34\u{2069} 56",
        "привет\u{2066}мир 123\u{2069}конец",
        "a\u{2066}b\u{2066}c\u{2069}d\u{2069}e",
        "\u{2066}\u{2066}вложенный\u{2069}\u{2069}",
    ];
    for text in samples {
        let expected = slow(text);
        assert_eq!(resolve_bidi_runs(text, false), expected, "{text:?}");
        let mut known = Vec::new();
        resolve_bidi_runs_known_ascii(text, false, text.is_ascii(), &mut known);
        assert_eq!(known, expected, "{text:?}");
    }
}

#[test]
fn ltr_isolate_fast_path_falls_back_for_unsafe_text() {
    let slow = |text: &str| {
        let mut runs = Vec::new();
        super::resolve_bidi_slow(text, false, &mut runs);
        runs
    };
    let samples = [
        "a\u{2066}b",
        "a\u{2069}b",
        "\u{2066}a\u{2067}b\u{2069}",
        "\u{2066}a\u{2068}b\u{2069}",
        "a\u{2066}b\u{2069}\u{202d}c",
        "a\u{2066}אבג\u{2069}b",
        "a\u{2066}b\nc\u{2069}",
        "a\nb\u{2066}c\u{2069}",
        "\u{2066}a\u{2069}\u{202e}b",
    ];
    for text in samples {
        let expected = slow(text);
        let mut known = Vec::new();
        resolve_bidi_runs_known_ascii(text, false, text.is_ascii(), &mut known);
        assert_eq!(known, expected, "{text:?}");
    }
    let deep = format!("{}a{}", "\u{2066}".repeat(61), "\u{2069}".repeat(61));
    let expected = slow(&deep);
    let mut known = Vec::new();
    resolve_bidi_runs_known_ascii(&deep, false, false, &mut known);
    assert_eq!(known, expected);
}

#[test]
fn simple_grapheme_fast_path_matches_unicode_segmentation() {
    let samples = [
        "",
        "привет мир",
        "Привет, мир! 123",
        "Ёлка ёжик 42",
        "abc Привет 123",
        "e\u{0301}",
        "a\u{200d}b",
        "a\r\nb",
        "«привет»",
        "🇺🇸 флаг",
        "ПРИВЕТ\nМИР",
        "привет\t123",
    ];
    for text in samples {
        let mut expected: Vec<u32> = text
            .grapheme_indices(true)
            .map(|(offset, _)| offset as u32)
            .collect();
        expected.push(text.len() as u32);
        assert_eq!(grapheme_boundaries(text), expected, "{text:?}");
        let mut into = Vec::new();
        super::grapheme_boundaries_into(text, &mut into);
        assert_eq!(into, expected, "{text:?}");
    }
}

#[test]
fn every_char_that_can_change_an_isolate_level_takes_the_slow_path() {
    use BidiClass::{AL, AN, B, BN, FSI, LRE, LRI, LRO, PDF, PDI, R, RLE, RLI, RLO};
    for ch in '\0'..=char::MAX {
        let class = bidi_class(ch);
        let matters = matches!(
            class,
            AL | AN | B | BN | FSI | LRE | LRI | LRO | PDF | PDI | R | RLE | RLI | RLO
        );
        let is_seen = char_may_trigger_bidi(ch) || splits_ltr_isolates(ch);
        assert!(is_seen || !matters, "{ch:?} is {class:?}");
    }
}

/// Compare the breaks with those of the segmenter, and return whether the short way was taken.
fn has_cyrillic_shortcut(text: &str) -> bool {
    let (mut found, mut expected) = (Vec::new(), Vec::new());
    let cfg = LineBreakConfig::default();
    line_break_opportunities_configured(text, false, cfg, &mut found);
    segmented_line_breaks(text, false, cfg, &mut expected);
    assert_eq!(found, expected, "{text:?}");
    cyrillic_as_ascii(text).is_some()
}

#[test]
fn cyrillic_text_breaks_as_the_segmenter_breaks_it() {
    let mut chars: Vec<char> = (' '..='~').collect();
    chars.extend(['\t', '\n', '\r', 'я']);
    for &x in &chars {
        for &y in &chars {
            for text in [
                format!("я{x}{y}я"),
                format!("{x}я{y}"),
                format!("я {x}{y}5"),
            ] {
                has_cyrillic_shortcut(&text);
            }
        }
    }
    for text in [
        "Привет, мир. Это 2024 год (по-русски); ещё 1990-е: да.",
        "Новая строка\r\nещё\tодна\n\n  пробелы  в конце  ",
        "я",
    ] {
        assert!(has_cyrillic_shortcut(text), "{text:?}");
    }
    for ch in ['«', '—', '\u{A0}', '\u{AD}', '\u{301}', '中', '!', '/', '"'] {
        assert!(!has_cyrillic_shortcut(&format!("я{ch}я")), "{ch:?}");
    }
}
