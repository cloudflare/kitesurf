// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::AtomTable;
use crate::parser::parse_script;

fn reset_counters() {
    super::FULL_REGEX_COMPILES.with(|count| count.set(0));
    super::VALIDATE_REGEXP_CALLS.with(|count| count.set(0));
}

fn full_compiles() -> usize {
    super::FULL_REGEX_COMPILES.with(|count| count.get())
}

fn validate_calls() -> usize {
    super::VALIDATE_REGEXP_CALLS.with(|count| count.get())
}

#[test]
fn parsing_regex_literals_does_not_compile_regexes() {
    let mut alternatives = String::from("let r=/a");
    for index in 1..=500 {
        alternatives.push_str(&format!("|a{index}"));
    }
    alternatives.push_str("/;");
    reset_counters();
    let mut atoms = AtomTable::new();
    for source in [
        alternatives.as_str(),
        "let r = /^\\s*\\|?/i;",
        "let r = /(?<n>a)\\k<n>/u;",
        "let r = /[\\uD800-\\uDBFF]/;",
    ] {
        parse_script(source, &mut atoms, false).expect("parse");
    }
    assert_eq!(full_compiles(), 0);
}

#[test]
fn invalid_regex_literals_still_fail_at_parse_time() {
    for (source, message) in [
        ("let r = /(/;", "Invalid regular expression: "),
        ("let r = /a/gg;", "Invalid regular expression flags"),
        ("let r = /a/uv;", "Invalid regular expression flags"),
        ("let r = /\\p{Invalid}/u;", "Invalid regular expression: "),
    ] {
        let mut atoms = AtomTable::new();
        let error = parse_script(source, &mut atoms, false).expect_err("must reject");
        assert_eq!(error.kind, ErrorKind::SyntaxError, "{source}");
        assert!(
            error.message.starts_with(message),
            "{source}: {}",
            error.message
        );
    }
    let mut atoms = AtomTable::new();
    assert!(parse_script("let r=/a/g;", &mut atoms, false).is_ok());
    assert!(compile(&units("a"), flags(0)).is_ok());
}

#[test]
fn regex_validation_work_is_flat_in_alternatives() {
    for count in [250usize, 500, 1000] {
        let mut source = String::from("let r=/a0");
        for index in 1..count {
            source.push_str(&format!("|a{index}"));
        }
        source.push_str("/;");
        reset_counters();
        let mut atoms = AtomTable::new();
        parse_script(&source, &mut atoms, false).expect("parse");
        assert_eq!(full_compiles(), 0, "alternatives={count}");
        assert_eq!(validate_calls(), 1, "alternatives={count}");
    }
}

#[test]
fn valid_literals_caches_large_patterns_and_separates_flags() {
    let mut pattern = String::from("vlit_cache_0");
    for index in 1..150 {
        pattern.push_str(&format!("|vlit_cache_{index}"));
    }
    assert!(pattern.len() > 512 && pattern.len() <= 4096);
    reset_counters();
    let mut atoms = AtomTable::new();
    for (source, calls) in [
        (format!("let a = /{pattern}/i;"), 1),
        (format!("let b = /{pattern}/i;"), 1),
        (format!("let c = /{pattern}/g;"), 2),
        (format!("let d = /{pattern}/g;"), 2),
        (format!("let e = /{pattern}/i;"), 2),
        (format!("let x = /vlit_huge_{}/;", "z".repeat(4200)), 3),
        (format!("let y = /vlit_huge_{}/;", "z".repeat(4200)), 4),
    ] {
        parse_script(&source, &mut atoms, false).expect("parse");
        assert_eq!(validate_calls(), calls);
    }
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn flags(bits: u16) -> RegExpFlags {
    RegExpFlags(bits)
}

fn heap_text(heap: &Heap, id: StringId) -> String {
    String::from_utf16_lossy(&heap.strings.code_units(id))
}

fn match_range(result: Option<RegExpMatch>) -> Range<u32> {
    result.expect("match").range
}

fn compile(pattern: &[u16], flags: RegExpFlags) -> Result<CompiledRegExp, JsError> {
    let named = scan_pattern(pattern, flags.0 & RegExpFlags::UNICODE_SETS != 0).named;
    CompiledRegExp::compile_with(pattern, flags, named)
}

fn exec_at(
    heap: &mut Heap,
    pattern: &str,
    bits: u16,
    input: StringId,
    start: u32,
) -> Option<RegExpMatch> {
    let pattern = heap.strings.intern_str(pattern);
    let units = heap.strings.code_units(pattern);
    let compiled = compile(&units, flags(bits)).expect("exec");
    compiled.exec_heap(heap, input, start)
}

fn assert_escape(heap: &mut Heap, input: StringId, expected: &str) {
    let escaped = escape_regexp_pattern(heap, input).expect("escape");
    assert_eq!(heap_text(heap, escaped), expected);
}

#[test]
fn flags_parse_validate_and_sort() {
    let parsed = parse_regexp_flags("yusimg").expect("valid flags");
    assert_eq!(regexp_flags_to_string(parsed), "gimsuy");
    assert_eq!(
        parse_regexp_flags("dgy").expect("valid flags").0,
        RegExpFlags::HAS_INDICES | RegExpFlags::GLOBAL | RegExpFlags::STICKY
    );
    for bad in ["gg", "uv", "vu", "z", "é", "ggim"] {
        let err = parse_regexp_flags(bad).expect_err("must reject");
        assert_eq!(err.kind, ErrorKind::SyntaxError);
    }
    let dup = parse_regexp_flags_units(&[u16::from(b'g'), u16::from(b'g')]);
    assert_eq!(dup.expect_err("dup").kind, ErrorKind::SyntaxError);
    assert!(validate_regexp_flags(flags(0x8000)).is_err());
    let both = RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS;
    assert!(validate_regexp_flags(flags(both)).is_err());
    let compiled = compile(&units("a"), flags(RegExpFlags::UNICODE_SETS));
    assert!(compiled.is_ok());
}

#[test]
fn cache_reuses_hits_and_evicts_lru_at_capacity() {
    let mut cache = RegExpCache::new();
    let plain = flags(0);
    let cold = cache.compile(&units("a"), plain).expect("compile");
    let p0 = cache.compile(&units("p0"), plain).expect("compile");
    for index in 1..(REGEXP_CACHE_CAPACITY - 1) {
        let pattern = format!("p{index}");
        cache.compile(&units(&pattern), plain).expect("compile");
    }
    assert_eq!(cache.len(), REGEXP_CACHE_CAPACITY);
    let hit = cache.compile(&units("a"), plain).expect("hit");
    assert!(Rc::ptr_eq(&cold, &hit));
    cache.compile(&units("p63"), plain).expect("compile");
    assert_eq!(cache.len(), REGEXP_CACHE_CAPACITY);
    let p0_again = cache.compile(&units("p0"), plain).expect("compile");
    assert!(!Rc::ptr_eq(&p0, &p0_again));
    let hit_again = cache.compile(&units("a"), plain).expect("hit");
    assert!(Rc::ptr_eq(&cold, &hit_again));
    let insensitive = cache
        .compile(&units("a"), flags(RegExpFlags::IGNORE_CASE))
        .expect("compile");
    assert!(!Rc::ptr_eq(&cold, &insensitive));
}

#[test]
fn match_returns_captures_named_indices_and_sticky() {
    let err = compile(&units("("), flags(0)).expect_err("bad group");
    assert_eq!(err.kind, ErrorKind::SyntaxError);
    let mut heap = Heap::new();
    let input = heap.strings.intern_str("2026-12");
    let pattern = r"(?<year>\d{4})-(?<month>\d{2})";
    let matched = exec_at(&mut heap, pattern, 0, input, 0).expect("match");
    assert_eq!(matched.range, 0..7);
    assert_eq!(matched.captures, vec![Some(0..4), Some(5..7)]);
    assert_eq!(matched.named_groups.len(), 2);
    assert_eq!(matched.named_groups[0].0.as_ref(), "year");
    assert_eq!(matched.named_groups[0].1, 1);
    assert_eq!(matched.named_groups[1].0.as_ref(), "month");
    assert_eq!(matched.named_groups[1].1, 2);
    assert_eq!(matched.named_group_range("month"), Some(5..7));
    assert_eq!(matched.group_range(0), Some(0..7));
    assert!(matched.indices.is_none());

    let input = heap.strings.intern_str("ac");
    let indexed = exec_at(&mut heap, "(a)(b)?", RegExpFlags::HAS_INDICES, input, 0).expect("match");
    assert_eq!(indexed.range, 0..1);
    assert_eq!(indexed.captures, vec![Some(0..1), None]);
    let expected = [Some(0..1), Some(0..1), None];
    assert_eq!(indexed.indices.as_deref(), Some(&expected[..]));

    let sticky = RegExpFlags::STICKY;
    let input = heap.strings.intern_str("ab");
    assert!(exec_at(&mut heap, "b", sticky, input, 0).is_none());
    let at_one = exec_at(&mut heap, "b", sticky, input, 1).expect("match");
    assert_eq!(at_one.range, 1..2);
}

#[test]
fn latin1_fast_path_keeps_utf16_offsets() {
    let mut heap = Heap::new();
    let latin = heap.strings.intern_str("café");
    let matched = exec_at(&mut heap, "é", 0, latin, 0).expect("match");
    assert_eq!(matched.range, 3..4);
    let ascii = heap.strings.intern_str("abc");
    let matched = exec_at(&mut heap, "b", 0, ascii, 0).expect("match");
    assert_eq!(matched.range, 1..2);
}

#[test]
fn utf16_and_str_paths_handle_non_bmp_and_lone_surrogates() {
    let mut heap = Heap::new();
    let emoji_input = heap.strings.intern_str("a😀b");
    let unicode = RegExpFlags::UNICODE;
    let matched = exec_at(&mut heap, "😀", unicode, emoji_input, 0);
    assert_eq!(match_range(matched), 1..3);
    let matched = exec_at(&mut heap, "b", 0, emoji_input, 0);
    assert_eq!(match_range(matched), 3..4);

    let lone = heap.strings.intern_utf16(&[0x0061, 0xD800, 0x0062]);
    let matched = exec_at(&mut heap, "a.b", 0, lone, 0);
    assert_eq!(match_range(matched), 0..3);

    let greek = heap.strings.intern_str("αβγ");
    assert!(heap.strings.is_utf16(greek));
    let matched = exec_at(&mut heap, "β", 0, greek, 0);
    assert_eq!(match_range(matched), 1..2);
}

#[test]
fn advance_string_index_handles_surrogate_pairs() {
    let units = [0xD83D, 0xDE00, 0x0041, 0xD800];
    assert_eq!(advance_string_index(&units, 0, false), 1);
    assert_eq!(advance_string_index(&units, 0, true), 2);
    assert_eq!(advance_string_index(&units, 2, true), 3);
    assert_eq!(advance_string_index(&units, 3, true), 4);
    assert_eq!(advance_string_index(&units, 3, false), 4);
    assert_eq!(advance_string_index(&[0x0041], 0, true), 1);
}

#[test]
fn escape_regexp_pattern_matches_es2025_escape() {
    let mut heap = Heap::new();
    let pair = heap.strings.intern_utf16(&[0x0041, 0xD800, 0xDC00]);
    assert_escape(&mut heap, pair, "\\x41𐀀");
    let lone = heap.strings.intern_utf16(&[0x0041, 0xD800, 0x0042]);
    assert_escape(&mut heap, lone, "\\x41\\ud800B");
    let cases = [
        ("The Quick Brown Fox", r"\x54he\x20Quick\x20Brown\x20Fox"),
        ("1a-b=c", r"\x31a\x2db\x3dc"),
        ("^*$\\.+?()[]{}|/", r"\^\*\$\\\.\+\?\(\)\[\]\{\}\|\/"),
        (" \t\n\r\u{000b}\u{000c}", r"\x20\t\n\r\v\f"),
        ("\u{00a0}\u{2028}é😀_", r"\xa0\u2028é😀_"),
    ];
    for (input, expected) in cases {
        let input = heap.strings.intern_str(input);
        assert_escape(&mut heap, input, expected);
    }
}

#[test]
fn regexp_source_escaping_matches_es2025() {
    let mut heap = Heap::new();
    let cases = [
        ("", "(?:)"),
        ("/[/]", r"\/[/]"),
        ("a\nb\rc\u{2028}d\u{2029}e\\/", r"a\nb\rc\u2028d\u2029e\/"),
    ];
    for (input, expected) in cases {
        let input = heap.strings.intern_str(input);
        let source = escape_regexp_source(&mut heap, input).expect("source");
        assert_eq!(heap_text(&heap, source), expected);
    }
}

#[test]
fn escape_regexp_limits_match_output_size() {
    let mut heap = Heap::new();
    heap.strings.set_max_string_units(11);
    let lone = heap.strings.intern_utf16(&[0xD800, 0xD800]);
    let error = escape_regexp_pattern(&mut heap, lone).expect_err("too long");
    assert_eq!(error.kind, ErrorKind::RangeError);
    let one = heap.strings.intern_utf16(&[0xD800]);
    escape_regexp_pattern(&mut heap, one).expect("fits");
    let controls = heap
        .strings
        .intern_utf16(&[0x0009, 0x0009, 0x0009, 0x0009, 0x0009, 0x0009]);
    let error = escape_regexp_pattern(&mut heap, controls).expect_err("too long");
    assert_eq!(error.kind, ErrorKind::RangeError);
    let tab = heap.strings.intern_utf16(&[0x0009]);
    let escaped = escape_regexp_pattern(&mut heap, tab).expect("fits");
    assert_eq!(heap_text(&heap, escaped), "\\t");
    let lines = heap.strings.intern_utf16(&[0x2028, 0x2028]);
    let error = escape_regexp_source(&mut heap, lines).expect_err("too long");
    assert_eq!(error.kind, ErrorKind::RangeError);
    let line = heap.strings.intern_utf16(&[0x2028]);
    let escaped = escape_regexp_source(&mut heap, line).expect("fits");
    assert_eq!(heap_text(&heap, escaped), "\\u2028");
}

#[test]
fn parsed_literal_cache_reuses_ir_clears_and_skips_leading_loop() {
    super::clear_parsed_literals();
    reset_counters();
    let mut atoms = AtomTable::new();
    parse_script(
        "let a = /^re_parsed_anchor$/; let b = /re_parsed_sticky/y; \
         let c = /re_parsed_plain/; let d = /re_parsed_loop+x/;",
        &mut atoms,
        false,
    )
    .expect("parse");
    assert_eq!(full_compiles(), 0);
    assert!(super::parsed::take(&units("^re_parsed_anchor$"), flags(0)).is_some());
    assert!(super::parsed::take(&units("re_parsed_sticky"), flags(RegExpFlags::STICKY)).is_some());
    assert!(super::parsed::take(&units("re_parsed_plain"), flags(0)).is_some());
    assert!(super::parsed::take(&units("re_parsed_loop+x"), flags(0)).is_none());
    assert!(super::parsed::take(&units("^re_parsed_anchor$"), flags(0)).is_none());
    let mut atoms = AtomTable::new();
    parse_script("let e = /^re_parsed_clear$/;", &mut atoms, false).expect("parse");
    super::clear_parsed_literals();
    assert!(super::parsed::take(&units("^re_parsed_clear$"), flags(0)).is_none());
    let mut atoms = AtomTable::new();
    parse_script(
        "let f = /^re_parsed_sweep_keep$/; let g = /^re_parsed_sweep_drop$/;",
        &mut atoms,
        false,
    )
    .expect("parse");
    super::sweep_parsed_literals();
    assert!(super::parsed::take(&units("^re_parsed_sweep_keep$"), flags(0)).is_some());
    super::sweep_parsed_literals();
    assert!(super::parsed::take(&units("^re_parsed_sweep_drop$"), flags(0)).is_none());
}
