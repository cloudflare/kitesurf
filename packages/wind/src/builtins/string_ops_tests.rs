// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

use crate::counters::{Event, total};
use crate::value::Value;
#[cfg(feature = "local-unicode-normalize")]
use NormalizationForm::{Nfc, Nfd, Nfkc, Nfkd};
const EMPTY: StringId = StringId::EMPTY;
fn s(heap: &mut Heap, text: &str) -> StringId {
    let units: Vec<u16> = text.encode_utf16().collect();
    heap.strings.intern_utf16(&units)
}
fn su(heap: &mut Heap, units: &[u16]) -> StringId {
    heap.strings.intern_utf16(units)
}
fn u(heap: &Heap, id: StringId) -> Vec<u16> {
    heap.strings.code_units(id)
}
fn t(heap: &Heap, id: StringId) -> String {
    String::from_utf16_lossy(&u(heap, id))
}
fn lat(heap: &mut Heap, id: StringId) -> bool {
    heap.strings.as_latin1(id).is_some()
}
fn m(heap: &mut Heap, run: impl FnOnce(&mut Heap) -> StringId) -> String {
    let id = run(heap);
    t(heap, id)
}
#[cfg(feature = "local-unicode-normalize")]
fn norm(heap: &mut Heap, id: StringId, form: NormalizationForm) -> String {
    let out = normalize(heap, id, form).expect("normalize");
    t(heap, out)
}
fn match_starts(heap: &mut Heap, hay: StringId, needle: StringId, limit: usize) -> MatchStarts {
    try_match_starts(heap, hay, needle, limit).expect("match_starts")
}
fn split_str(heap: &mut Heap, id: StringId, sep: Option<StringId>, limit: usize) -> Vec<Value> {
    try_split_str(heap, id, sep, limit).expect("split_str")
}
fn split_flat_byte(heap: &mut Heap, id: StringId, needle: u8, limit: usize) -> Vec<Value> {
    try_split_flat_byte(heap, id, needle, limit).expect("split_flat_byte")
}
fn st(heap: &mut Heap, id: StringId, sep: Option<StringId>, lim: usize) -> Vec<String> {
    let parts = split_str(heap, id, sep, lim);
    parts.iter().map(|&part| t(heap, text_id(part))).collect()
}
fn text_id(value: Value) -> StringId {
    value.as_string().expect("a string")
}
fn is_range<T>(result: Result<T, JsError>) -> bool {
    matches!(result, Err(err) if err.kind == ErrorKind::RangeError)
}
fn cs(heap: &mut Heap, text: &str, up: bool) -> String {
    let id = s(heap, text);
    let out = if up {
        to_upper_case(heap, id).expect("upper")
    } else {
        to_lower_case(heap, id).expect("lower")
    };
    t(heap, out)
}
#[test]
fn byte_and_substring_search_match_scalar() {
    for len in [0usize, 1, 7, 8, 15, 16, 31, 32, 33, 65] {
        for needle in [0u8, b'a', 0x80, 0xFF] {
            let mut hay: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let first = hay.iter().position(|&b| b == needle);
            let last = hay.iter().rposition(|&b| b == needle);
            assert_eq!(find_byte(&hay, needle), first);
            assert_eq!(rfind_byte(&hay, needle), last);
            if len > 3 {
                hay[len / 2] = needle;
                let f = hay.iter().position(|&b| b == needle);
                let l = hay.iter().rposition(|&b| b == needle);
                assert_eq!(find_byte(&hay, needle), f);
                assert_eq!(rfind_byte(&hay, needle), l);
            }
        }
    }
    let mut hit = vec![b'x'; 70];
    for pos in [0usize, 15, 16, 31, 32, 33, 69] {
        hit[pos] = 0xFF;
        assert_eq!(find_byte(&hit, 0xFF), Some(pos));
        assert_eq!(rfind_byte(&hit, 0xFF), Some(pos));
        hit[pos] = b'x';
    }
    assert_eq!(find_byte_swar(&hit, b'y'), None);
    assert_eq!(find_byte(&[0x80, 0x00], 0x00), Some(1));
    let units = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
    let hay = b"abcabcabcabcabcabc";
    for pat in [&b""[..], b"a", b"abcabcabcabcabcab", b"z"] {
        let first = if pat.is_empty() {
            Some(0)
        } else {
            hay.windows(pat.len()).position(|w| w == pat)
        };
        let last = if pat.is_empty() {
            Some(hay.len())
        } else {
            hay.windows(pat.len()).rposition(|w| w == pat)
        };
        assert_eq!(find_bytes(hay, pat), first);
        assert_eq!(rfind_bytes(hay, pat), last);
    }
    let needle = units("ababababababX");
    let long = units("ababababababXabababababab");
    let rest = units("xababababababXababababababX");
    assert_eq!(
        (find_units(&long, &needle), rfind_units(&rest, &needle)),
        (Some(0), Some(14))
    );
    assert_eq!(find_units(&units("aaab"), &units("aab")), Some(1));
    assert_eq!(rfind_units(&units("aaaa"), &units("aa")), Some(2));
    assert_eq!(rfind_units(&units("abc"), &[]), Some(3));
}
#[test]
fn arena_search_follows_ecmascript_semantics() {
    let mut heap = Heap::new();
    let hay = s(&mut heap, "abc");
    let ab = s(&mut heap, "ab");
    let b = s(&mut heap, "b");
    let bc = s(&mut heap, "bc");
    let wide = s(&mut heap, "a😀b😀c");
    let face = s(&mut heap, "😀");
    let cafe = s(&mut heap, "café");
    assert_eq!(index_of(&mut heap, hay, b, -1), Some(1));
    assert_eq!(index_of(&mut heap, hay, ab, 1), None);
    assert_eq!(index_of(&mut heap, hay, EMPTY, 9), Some(3));
    assert_eq!(last_index_of(&mut heap, hay, b, 99), Some(1));
    assert_eq!(last_index_of(&mut heap, hay, EMPTY, -5), Some(0));
    assert!(includes(&mut heap, hay, ab, 0) && !includes(&mut heap, hay, ab, 2));
    assert!(starts_with(&mut heap, hay, EMPTY, 4));
    assert!(!starts_with(&mut heap, hay, ab, 2));
    assert!(ends_with(&mut heap, hay, bc, 3) && !ends_with(&mut heap, hay, ab, 1));
    assert!(ends_with(&mut heap, hay, EMPTY, -1));
    assert_eq!(index_of(&mut heap, wide, face, 2), Some(4));
    assert_eq!(last_index_of(&mut heap, wide, face, 4), Some(4));
    assert_eq!(index_of(&mut heap, cafe, face, 0), None);
}
#[test]
fn trim_covers_ecmascript_whitespace() {
    let mut heap = Heap::new();
    let ws = "\u{0009}\u{000A}\u{000B}\u{000C}\u{000D}\u{0020}\u{00A0}\u{1680}\u{2000}\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";
    let id = s(&mut heap, &format!("{ws}core x{ws}"));
    let nel = s(&mut heap, "\u{0085} a \u{0085}");
    let blank = s(&mut heap, " \u{00A0}\t");
    let latin = s(&mut heap, "\u{00A0}café ");
    assert_eq!(m(&mut heap, |h| trim(h, id)), "core x");
    assert_eq!(m(&mut heap, |h| trim(h, nel)), "\u{0085} a \u{0085}");
    assert_eq!(trim(&mut heap, blank), EMPTY);
    assert_eq!(m(&mut heap, |h| trim(h, latin)), "café");
    let latin_trimmed = trim(&mut heap, latin);
    assert!(lat(&mut heap, latin_trimmed));
    let start = m(&mut heap, |h| trim_start(h, id));
    let end = m(&mut heap, |h| trim_end(h, id));
    assert_eq!(start, format!("core x{ws}"));
    assert_eq!(end, format!("{ws}core x"));
}
#[test]
fn case_mapping_uses_swar_and_special_casing() {
    let mut heap = Heap::new();
    let text = "Hello WORLD 0123456789 abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let id = s(&mut heap, text);
    let lower = to_lower_case(&mut heap, id).expect("lower");
    let upper = to_upper_case(&mut heap, lower).expect("upper");
    assert_eq!(t(&heap, lower), text.to_ascii_lowercase());
    assert_eq!(t(&heap, upper), text.to_ascii_uppercase());
    let plain = s(&mut heap, "already lower 123");
    assert_eq!(to_lower_case(&mut heap, plain).expect("lower"), plain);
    assert_eq!(cs(&mut heap, "straße", true), "STRASSE");
    assert_eq!(cs(&mut heap, "µ", true), "Μ");
    assert_eq!(cs(&mut heap, "İ", false), "i\u{0307}");
    assert_eq!(cs(&mut heap, "ΑΣ", false), "ας");
    assert_eq!(cs(&mut heap, "Α.Σ", false), "α.ς");
    assert_eq!(cs(&mut heap, "😀ABC", false), "😀abc");
    let stray = su(&mut heap, &[0x41, 0xD800, 0x42]);
    let cafe = s(&mut heap, "café");
    let micro = s(&mut heap, "µ");
    let stray_lower = to_lower_case(&mut heap, stray).expect("lower");
    let cafe_upper = to_upper_case(&mut heap, cafe).expect("upper");
    let micro_upper = to_upper_case(&mut heap, micro).expect("upper");
    assert_eq!(u(&heap, stray_lower), vec![0x61, 0xD800, 0x62]);
    assert_eq!(t(&heap, cafe_upper), "CAFÉ");
    assert!(lat(&mut heap, cafe_upper) && !lat(&mut heap, micro_upper));
}
#[test]
fn latin1_case_mapping_matches_unicode_for_every_byte() {
    let mut heap = Heap::new();
    for to_upper in [false, true] {
        for byte in 0..=255u8 {
            let id = heap.strings.intern_latin1(&[byte]);
            let out = if to_upper {
                to_upper_case(&mut heap, id).expect("upper")
            } else {
                to_lower_case(&mut heap, id).expect("lower")
            };
            let ch = char::from(byte);
            let expected: String = if to_upper {
                ch.to_uppercase().collect()
            } else {
                ch.to_lowercase().collect()
            };
            assert_eq!(t(&heap, out), expected, "byte {byte:#x} upper {to_upper}");
        }
    }
    let text = s(&mut heap, "crème brûlée à la carte — déjà vu");
    let lower = to_lower_case(&mut heap, text).expect("lower");
    assert_eq!(lower, text, "text already lowercase is unchanged");
    let mixed = s(&mut heap, "Crème déjà");
    let lowered = to_lower_case(&mut heap, mixed).expect("lower");
    assert_eq!(t(&heap, lowered), "crème déjà");
    assert!(lat(&mut heap, lowered));
    let accents = s(&mut heap, "café ÿ");
    assert!(lat(&mut heap, accents));
    let upper = to_upper_case(&mut heap, accents).expect("upper");
    assert_eq!(t(&heap, upper), "CAFÉ Ÿ");
    assert!(!lat(&mut heap, upper));
}
#[test]
fn short_pad_builds_inline_text_and_long_pad_stays_flat() {
    let mut heap = Heap::new();
    let digit = s(&mut heap, "7");
    let zero = s(&mut heap, "0");
    let padded = pad_start(&mut heap, digit, 4, zero).expect("pad");
    assert_eq!(t(&heap, padded), "0007");
    assert!(lat(&mut heap, padded));
    let end = pad_end(&mut heap, digit, 4, zero).expect("end");
    assert_eq!(t(&heap, end), "7000");
    let long = pad_start(&mut heap, digit, 20, zero).expect("long pad");
    assert_eq!(t(&heap, long), format!("{}7", "0".repeat(19)));
    let accent = heap.strings.intern_latin1(&[0xE9]);
    let latin = pad_start(&mut heap, digit, 4, accent).expect("latin");
    assert_eq!(t(&heap, latin), "ééé7");
    let wide_fill = s(&mut heap, "α");
    let wide = pad_start(&mut heap, digit, 4, wide_fill).expect("wide");
    assert_eq!(t(&heap, wide), "ααα7");
}
#[cfg(feature = "local-unicode-normalize")]
#[test]
fn normalization_handles_latin1_astral_and_lone_surrogates() {
    let mut heap = Heap::new();
    let ascii = s(&mut heap, "plain ASCII 123");
    let decomposed = s(&mut heap, "Cafe\u{0301}");
    let ligature = s(&mut heap, "ﬁ😀");
    let lone = su(&mut heap, &[0x61, 0xD800, 0x0301]);
    assert_eq!(normalize(&mut heap, ascii, Nfkd).expect("ascii"), ascii);
    let nfc = normalize(&mut heap, decomposed, Nfc).expect("nfc");
    assert_eq!(t(&heap, nfc), "Café");
    assert!(lat(&mut heap, nfc));
    assert_eq!(norm(&mut heap, nfc, Nfd), "Cafe\u{0301}");
    assert_eq!(norm(&mut heap, ligature, Nfkc), "fi😀");
    assert_eq!(norm(&mut heap, ligature, Nfkd), "fi😀");
    let lone_norm = normalize(&mut heap, lone, Nfc).expect("lone");
    assert_eq!(u(&heap, lone_norm), u(&heap, lone));
}
#[test]
fn well_formed_detects_and_repairs_lone_surrogates() {
    let mut heap = Heap::new();
    let latin = s(&mut heap, "café");
    let valid = s(&mut heap, "a😀b");
    let bad = su(&mut heap, &[0xD800, 0x61, 0xDC00, 0xD83D, 0xDE00]);
    assert!(is_well_formed(&heap, latin) && is_well_formed(&heap, valid));
    assert_eq!(to_well_formed(&mut heap, valid), valid);
    assert!(!is_well_formed(&heap, bad));
    let fixed = to_well_formed(&mut heap, bad);
    assert_eq!(u(&heap, fixed), vec![0xFFFD, 0x61, 0xFFFD, 0xD83D, 0xDE00]);
    assert!(is_well_formed(&heap, fixed));
    assert_eq!(to_well_formed(&mut heap, fixed), fixed);
}
#[test]
fn pad_and_repeat_preserve_code_units_and_latin1() {
    let mut heap = Heap::new();
    let x = s(&mut heap, "x");
    let ab = s(&mut heap, "ab");
    let face = s(&mut heap, "😀");
    let padded = pad_start(&mut heap, x, 5, ab).unwrap();
    let ended = pad_end(&mut heap, x, 5, ab).unwrap();
    let split = pad_start(&mut heap, x, 4, face).unwrap();
    let repeated = repeat(&mut heap, ab, 3).unwrap();
    let wide = repeat(&mut heap, face, 2).unwrap();
    assert_eq!(t(&heap, padded), "ababx");
    assert_eq!(t(&heap, ended), "xabab");
    assert_eq!(t(&heap, repeated), "ababab");
    assert!(lat(&mut heap, padded) && lat(&mut heap, repeated));
    assert_eq!(pad_start(&mut heap, x, 5, EMPTY).unwrap(), x);
    assert!(is_range(pad_start(&mut heap, x, i64::MAX, ab)));
    assert_eq!(u(&heap, split), vec![0xD83D, 0xDE00, 0xD83D, 0x78]);
    assert_eq!(repeat(&mut heap, ab, 0).unwrap(), EMPTY);
    assert!(is_range(repeat(&mut heap, ab, -1)));
    assert!(is_range(repeat(&mut heap, ab, i64::MAX)));
    assert_eq!(u(&heap, wide), vec![0xD83D, 0xDE00, 0xD83D, 0xDE00]);
}
#[test]
fn repeat_and_pad_use_the_shared_string_limit() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.heap.strings.set_max_string_units(11);
    for source in [r#""a".repeat(12)"#, r#""a".padStart(12)"#] {
        let wrapped = format!(
            "(function(){{try{{{source};return 'no error'}}catch(e){{return (e instanceof RangeError)+'|'+e.message}}}})()"
        );
        assert_eq!(
            engine.eval_script(&wrapped).unwrap(),
            "true|Invalid string length",
            "{source}"
        );
    }
}
#[test]
fn pad_with_empty_fill_returns_receiver_for_any_target_length() {
    let mut heap = Heap::new();
    let abc = s(&mut heap, "abc");
    assert_eq!(pad_start(&mut heap, abc, i64::MAX, EMPTY).unwrap(), abc);
    assert_eq!(pad_end(&mut heap, abc, i64::MAX, EMPTY).unwrap(), abc);

    let cases: &[(&str, &str)] = &[
        (
            r#"(() => {
                var calls = 0;
                var emptyObj = { toString() { calls++; return ''; } };
                var out = [
                    'abc'.padStart(Infinity, ''),
                    'abc'.padEnd(Infinity, ''),
                    'abc'.padStart(0x7fffffff, ''),
                    'abc'.padEnd(0x7fffffff, ''),
                    'abc'.padStart(Number.MAX_SAFE_INTEGER, ''),
                    'abc'.padEnd(Number.MAX_SAFE_INTEGER, ''),
                    'abc'.padStart(2 ** 30, emptyObj),
                    'abc'.padEnd(2 ** 30, emptyObj),
                    ''.padStart(Infinity, ''),
                    ''.padEnd(Infinity, ''),
                ];
                return out.join('|') + '#' + calls;
            })()"#,
            "abc|abc|abc|abc|abc|abc|abc|abc||#2",
        ),
        (
            r#"(() => {
                var out = [];
                for (var f of [
                    () => 'abc'.padStart(Infinity, ' '),
                    () => 'abc'.padEnd(Infinity, ' '),
                    () => 'abc'.padStart(2 ** 30),
                    () => 'abc'.padEnd(2 ** 30),
                    () => 'abc'.padStart(Infinity, Symbol()),
                    () => 'abc'.padEnd(Infinity, Symbol()),
                ]) {
                    try { out.push(f()); } catch (e) { out.push(e.name); }
                }
                return out.join('|');
            })()"#,
            "RangeError|RangeError|RangeError|RangeError|TypeError|TypeError",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(
            crate::eval_fresh(source).unwrap_or_else(|e| panic!("{source}: {e}")),
            *expected,
            "{source}"
        );
    }
}
#[test]
fn slicing_and_split_follow_ecmascript_rules() {
    let mut heap = Heap::new();
    let abc = s(&mut heap, "abc");
    let comma = s(&mut heap, ",");
    let list = s(&mut heap, "a,b,c");
    let face = s(&mut heap, "😀");
    let abcdef = s(&mut heap, "abcdef");
    let trailing = s(&mut heap, "a--b--");
    let dashes = s(&mut heap, "--");
    assert_eq!(m(&mut heap, |h| slice(h, abc, -2, None)), "bc");
    assert_eq!(m(&mut heap, |h| slice(h, abc, 1, Some(-1))), "b");
    assert_eq!(m(&mut heap, |h| substring(h, abc, 2, Some(0))), "ab");
    assert_eq!(m(&mut heap, |h| substring(h, abc, -1, Some(2))), "ab");
    assert_eq!(m(&mut heap, |h| substr(h, abcdef, -3, Some(2))), "de");
    assert_eq!(st(&mut heap, list, Some(comma), 2), vec!["a", "b"]);
    assert!(split_str(&mut heap, list, Some(comma), 0).is_empty());
    assert_eq!(split_str(&mut heap, list, Some(EMPTY), 10).len(), 5);
    assert!(split_str(&mut heap, EMPTY, Some(EMPTY), 10).is_empty());
    let halves = split_str(&mut heap, face, Some(EMPTY), 10);
    assert_eq!(u(&heap, text_id(halves[0])), vec![0xD83D]);
    assert_eq!(u(&heap, text_id(halves[1])), vec![0xDE00]);
    assert_eq!(
        st(&mut heap, trailing, Some(dashes), 10),
        vec!["a", "b", ""]
    );
}

#[test]
fn split_flat_byte_matches_split_str_across_lengths_and_limits() {
    let mut heap = Heap::new();
    let comma = s(&mut heap, ",");
    let long = "abcdefghij,".repeat(5);
    for text in [
        "",
        "abc",
        ",",
        ",,,",
        "a,b,c,d",
        "0123456789ABCD,0123456789ABCDE,x",
        "\u{e9},\u{e0},a,\u{e9}\u{e0}",
        long.as_str(),
    ] {
        let id = s(&mut heap, text);
        for lim in [0, 1, 2, 3, 10, usize::MAX] {
            let fast: Vec<String> = split_flat_byte(&mut heap, id, b',', lim)
                .iter()
                .map(|&part| t(&heap, text_id(part)))
                .collect();
            assert_eq!(
                fast,
                st(&mut heap, id, Some(comma), lim),
                "{text:?} lim={lim}"
            );
        }
    }
}

fn naive_find(hay: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len())
        .position(|window| window == needle)
}
fn naive_rfind(hay: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.is_empty() {
        return Some(hay.len());
    }
    if needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len())
        .rposition(|window| window == needle)
}
#[test]
fn unit_search_matches_naive_including_kmp_fallback() {
    let mut state = 0x1234_5678u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let alphabet = [0x61u16, 0x62, 0x0100];
    for _ in 0..2_000 {
        let hay_len = (next() % 40) as usize;
        let needle_len = (next() % 10) as usize;
        let hay: Vec<u16> = (0..hay_len)
            .map(|_| alphabet[(next() as usize) % alphabet.len()])
            .collect();
        let needle: Vec<u16> = (0..needle_len)
            .map(|_| alphabet[(next() as usize) % alphabet.len()])
            .collect();
        let forward = naive_find(&hay, &needle);
        let backward = naive_rfind(&hay, &needle);
        assert_eq!(find_units(&hay, &needle), forward);
        assert_eq!(find_units_with_limit(&hay, &needle, 0), forward);
        assert_eq!(find_units_with_limit(&hay, &needle, 2), forward);
        assert_eq!(rfind_units(&hay, &needle), backward);
        assert_eq!(rfind_units_with_limit(&hay, &needle, 0), backward);
        assert_eq!(rfind_units_with_limit(&hay, &needle, 2), backward);
    }
}
#[test]
fn quadratic_unit_search_switches_to_kmp() {
    let mut heap = Heap::new();
    let hay = s(&mut heap, &format!("{}Ā", "x".repeat(200_000)));
    let needle = s(&mut heap, &format!("{}y", "x".repeat(10_000)));
    assert_eq!(index_of(&mut heap, hay, needle, 0), None);
    assert_eq!(last_index_of(&mut heap, hay, needle, 300_000), None);
    let wide_hay = s(&mut heap, &"x".repeat(80));
    let wide_needle = s(&mut heap, "xĀ");
    assert_eq!(index_of(&mut heap, wide_hay, wide_needle, 0), None);
    assert_eq!(last_index_of(&mut heap, wide_hay, wide_needle, 100), None);
    assert!(match_starts(&mut heap, wide_hay, wide_needle, 10).is_empty());
}
#[test]
fn empty_pattern_match_starts_iterates_positions() {
    let mut heap = Heap::new();
    let hay = s(&mut heap, "ab");
    let all: Vec<u32> = match_starts(&mut heap, hay, EMPTY, usize::MAX).collect();
    assert_eq!(all, vec![0, 1, 2]);
    let limited: Vec<u32> = match_starts(&mut heap, hay, EMPTY, 2).collect();
    assert_eq!(limited, vec![0, 1]);
    let none: Vec<u32> = match_starts(&mut heap, hay, EMPTY, 0).collect();
    assert!(none.is_empty());
    let starts = match_starts(&mut heap, hay, EMPTY, 3);
    assert_eq!(starts.len(), 3);
    assert!(!starts.is_empty());
}
#[cfg(feature = "local-unicode-normalize")]
#[test]
fn normalize_and_case_enforce_string_limit() {
    let mut heap = Heap::new();
    let ligature = s(&mut heap, &"ﬃ".repeat(4));
    let error = normalize_with_limit(&mut heap, ligature, Nfkd, 11).expect_err("too long");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
    let fitted = normalize_with_limit(&mut heap, ligature, Nfkd, 12).expect("fits");
    assert_eq!(t(&heap, fitted), "ffi".repeat(4));
}

#[test]
fn case_enforces_string_limit() {
    let mut heap = Heap::new();
    let sharp = s(&mut heap, &"ß".repeat(4));
    let error = case_with_limit(&mut heap, sharp, true, 7).expect_err("too long");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
    let fitted = case_with_limit(&mut heap, sharp, true, 8).expect("fits");
    assert_eq!(t(&heap, fitted), "SSSSSSSS");
}

#[test]
fn streaming_rope_checks_do_not_flatten() {
    let mut heap = Heap::new();
    let leaf = heap.strings.intern_latin1(b"ab");
    let mut rope = leaf;
    for _ in 1..40 {
        rope = heap.strings.rope(rope, leaf);
    }
    let needle = heap.strings.intern_latin1(b"abab");
    let is_rope = |heap: &Heap, id| {
        matches!(
            heap.strings.get(id),
            Some(crate::string::JsStringData::Rope { .. })
        )
    };
    assert!(starts_with(&mut heap, rope, needle, 0));
    assert!(starts_with(&mut heap, rope, needle, 2));
    assert!(!starts_with(&mut heap, rope, needle, 1));
    assert!(ends_with(&mut heap, rope, needle, 80));
    assert!(!ends_with(&mut heap, rope, needle, 79));
    assert!(is_rope(&heap, rope));
    let lower = to_lower_case(&mut heap, rope).expect("lower");
    assert_eq!(lower, rope);
    assert!(is_rope(&heap, rope));
}

#[cfg(feature = "local-unicode-normalize")]
#[test]
fn normalize_keeps_an_ascii_rope_flat() {
    let mut heap = Heap::new();
    let leaf = heap.strings.intern_latin1(b"ab");
    let mut rope = leaf;
    for _ in 1..40 {
        rope = heap.strings.rope(rope, leaf);
    }
    let is_rope = |heap: &Heap, id| {
        matches!(
            heap.strings.get(id),
            Some(crate::string::JsStringData::Rope { .. })
        )
    };
    let out = normalize(&mut heap, rope, Nfc).expect("ascii rope");
    assert_eq!(out, rope);
    assert!(is_rope(&heap, rope));
}

#[cfg(feature = "local-unicode-normalize")]
#[test]
fn huge_non_ascii_rope_normalize_at_limit_succeeds() {
    let mut heap = Heap::new();
    heap.strings.set_max_string_units(8);
    let leaf = heap.strings.intern_latin1(b"\xE9");
    let mut rope = leaf;
    for _ in 0..3 {
        rope = heap.strings.try_rope(rope, rope).expect("rope grows");
    }
    assert_eq!(heap.strings.len(rope), 8);
    let out = normalize(&mut heap, rope, Nfc).expect("normalize at limit");
    assert_eq!(out, rope);
    assert_eq!(heap.strings.to_rust_string_lossy(out), "éééééééé");
}

fn swar_parity(hay: &[u8], needle: &[u8]) {
    for start in 0..=hay.len() + 1 {
        let tail = hay.get(start..).unwrap_or(&[]);
        let want = needle.is_empty().then(|| start.min(hay.len())).or_else(|| {
            tail.windows(needle.len())
                .position(|w| w == needle)
                .map(|r| start + r)
        });
        assert_eq!(find_bytes_swar(hay, needle, start), want);
    }
}

#[test]
fn swar_find_bytes_matches_windows_and_latin1() {
    for offset in 0..8usize {
        let mut hay = vec![b'x'; offset + 40];
        for len in [2usize, 7, 8, 9, 15, 16, 17] {
            let pat = [vec![b'a'; len - 1], vec![b'b']].concat();
            hay.extend_from_slice(&pat);
            swar_parity(&hay, &pat);
        }
        for pat in [&b""[..], b"x", b"a", b"xy"] {
            swar_parity(&hay, pat);
        }
    }
    for b in 0x80u8..=0xFF {
        let hay = [vec![b'q'; 17], vec![b, 0x7F, b, b], vec![b; 20]].concat();
        for pat in [vec![b], vec![b, 0x7F, b, b], vec![b; 16]] {
            swar_parity(&hay, &pat);
        }
    }
    let mut hay = vec![b'a'; 128];
    hay.push(b'b');
    for len in [2usize, 8, 9, 17] {
        swar_parity(&hay, &[vec![b'a'; len - 1], vec![b'b']].concat());
    }
}

#[cfg(feature = "local-unicode-normalize")]
#[test]
fn normalize_u_fdfa_limit_and_streaming_well_formed() {
    let mut heap = Heap::new();
    let ligature = s(&mut heap, "\u{FDFA}");
    let full = normalize(&mut heap, ligature, Nfkd).expect("decomposes");
    let len = heap.strings.len(full) as usize;
    assert!(len > 1);
    let error = normalize_with_limit(&mut heap, ligature, Nfkd, len - 1).expect_err("too long");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
    let fitted = normalize_with_limit(&mut heap, ligature, Nfkd, len).expect("fits");
    assert_eq!(t(&heap, fitted), t(&heap, full));
}

#[test]
fn streaming_well_formed_rope_checks() {
    let mut heap = Heap::new();
    let lead = su(&mut heap, &[0xD83D]);
    let trail = su(&mut heap, &[0xDE00]);
    let ok = heap.strings.rope(lead, trail);
    let ascii = s(&mut heap, "a");
    let bad = heap.strings.rope(lead, ascii);
    assert!(is_well_formed(&heap, ok));
    assert!(!is_well_formed(&heap, bad));
    assert!(matches!(
        heap.strings.get(ok),
        Some(crate::string::JsStringData::Rope { .. })
    ));
    assert!(matches!(
        heap.strings.get(bad),
        Some(crate::string::JsStringData::Rope { .. })
    ));
}

#[test]
fn try_split_builders_pass_the_old_array_limit() {
    let mut heap = Heap::new();
    let over = 1_048_577usize;
    let big = heap.strings.intern_latin1(&vec![b','; over]);
    let split = try_split_str(&mut heap, big, Some(EMPTY), usize::MAX).expect("split");
    assert_eq!(split.len(), over);
    let flat = try_split_flat_byte(&mut heap, big, b',', usize::MAX).expect("byte split");
    assert_eq!(flat.len(), over + 1);
    let short = s(&mut heap, "ab");
    let ok = try_split_str(&mut heap, short, Some(EMPTY), usize::MAX).expect("small split");
    assert_eq!(ok.len(), 2);
    let ok = try_split_flat_byte(&mut heap, short, b'a', 4).expect("small byte split");
    assert_eq!(ok.len(), 2);
}

#[test]
fn ascii_swar_case_covers_lengths_boundaries_and_char_at() {
    let mut engine = crate::Engine::new().expect("engine");
    let base = "@AZ[`az{AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    for len in [0usize, 1, 12, 13, 16, 56, 63, 64, 65, 128, 255, 256, 257] {
        let text: String = base.chars().cycle().take(len).collect();
        assert_eq!(
            engine
                .eval_script(&format!("'{}'.toLowerCase()", text))
                .expect("lower"),
            text.to_ascii_lowercase(),
            "lower len={len}"
        );
        assert_eq!(
            engine
                .eval_script(&format!("'{}'.toUpperCase()", text))
                .expect("upper"),
            text.to_ascii_uppercase(),
            "upper len={len}"
        );
    }
    let boundary = "@AZ[`az{";
    for offset in 0..8usize {
        let text = format!(
            "{}{}{}",
            "x".repeat(offset),
            boundary,
            "y".repeat(8 - offset)
        );
        assert_eq!(
            engine
                .eval_script(&format!("'{}'.toLowerCase()", text))
                .expect("boundary lower"),
            text.to_ascii_lowercase()
        );
        assert_eq!(
            engine
                .eval_script(&format!("'{}'.toUpperCase()", text))
                .expect("boundary upper"),
            text.to_ascii_uppercase()
        );
    }
    assert_eq!(
        engine
            .eval_script("'already lower 123'.toLowerCase()")
            .expect("unchanged lower"),
        "already lower 123"
    );
    assert_eq!(
        engine
            .eval_script("'ALREADY UPPER 123'.toUpperCase()")
            .expect("unchanged upper"),
        "ALREADY UPPER 123"
    );
    let long = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCdEfGhIjKlMnOpQrStUvWxYz";
    let lower = long.to_ascii_lowercase();
    let upper = long.to_ascii_uppercase();
    for i in [0usize, 1, 7, 8, 12, 13, 31, 55, 56] {
        assert_eq!(
            engine
                .eval_script(&format!("'{}'.toLowerCase().charAt({})", long, i))
                .expect("charAt lower"),
            lower.chars().nth(i).into_iter().collect::<String>(),
            "lower charAt {i}"
        );
        assert_eq!(
            engine
                .eval_script(&format!("'{}'.toUpperCase().charAt({})", long, i))
                .expect("charAt upper"),
            upper.chars().nth(i).into_iter().collect::<String>(),
            "upper charAt {i}"
        );
    }

    let mut heap = Heap::new();
    let id = s(&mut heap, "AbCdEfGhIjKlM");
    for to_upper in [false, true] {
        let error = case_with_limit(&mut heap, id, to_upper, 12).expect_err("limit");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var s13 = 'abcdefghijklm'; var s13u = 'ABCDEFGHIJKLM'; var s100 = 'a'.repeat(100);",
        )
        .expect("limit setup");
    engine.realm_mut().vm.heap.strings.set_max_string_units(12);
    assert_eq!(
        engine.eval_script("s13.toLowerCase()").expect("lower"),
        "abcdefghijklm"
    );
    assert_eq!(
        engine.eval_script("s13u.toUpperCase()").expect("upper"),
        "ABCDEFGHIJKLM"
    );
    assert_eq!(
        engine.eval_script("s100.toUpperCase()").expect("upper100"),
        "A".repeat(100)
    );
    let agree = engine
        .eval_script(
            r#"Reflect.apply(String.prototype.toLowerCase, s13, []) === s13.toLowerCase()
                && Reflect.apply(String.prototype.toUpperCase, s13u, []) === s13u.toUpperCase()
                && Reflect.apply(String.prototype.toUpperCase, s100, []) === s100.toUpperCase()"#,
        )
        .expect("agree");
    assert_eq!(agree, "true");

    let mut engine = crate::Engine::new().expect("engine");
    let script = r#"
        let total = 0;
        for (let i = 0; i < 1000; i++) {
            total += "abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz".toLowerCase().length;
        }
        total;
    "#;
    engine.realm_mut().vm.reset_fuel(50);
    let error = engine.eval_script(script).expect_err("fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    engine.realm_mut().vm.reset_fuel(u64::MAX);

    let mut engine = crate::Engine::new().expect("engine");
    let s56: String = base.chars().cycle().take(56).collect();
    let s128: String = base.chars().cycle().take(128).collect();
    let warm = format!(
        r#"function spin(n) {{
            let t = 0;
            const a = '{}';
            const b = '{}';
            for (let i = 0; i < n; i++) {{
                t += a.toLowerCase().length + a.toUpperCase().length
                    + b.toLowerCase().length + b.toUpperCase().length;
            }}
            return t;
        }} spin(3);"#,
        s56, s128
    );
    engine.eval_script(&warm).expect("warm");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(10)").expect("spin"), "3680");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
}

#[test]
fn find_bytes_short_matches_scalar_across_lengths() {
    for len in [0usize, 1, 2, 3, 4, 5, 8, 9, 16] {
        let pat: Vec<u8> = (0..len)
            .map(|i| {
                if i == 0 || i + 1 == len {
                    b'a'
                } else {
                    b'b' + (i % 20) as u8
                }
            })
            .collect();
        let hay_len = 128usize;
        for pos in 0..=64usize {
            let mut hay = vec![0u8; hay_len];
            if len > 0 {
                hay[pos..pos + len].copy_from_slice(&pat);
            }
            let expected = if pat.is_empty() {
                Some(0)
            } else {
                hay.windows(pat.len()).position(|w| w == pat)
            };
            assert_eq!(
                find_bytes_short(&hay, &pat),
                expected,
                "len={len} pos={pos}"
            );
        }
        let miss_hay = vec![0u8; hay_len];
        let expected = if pat.is_empty() { Some(0) } else { None };
        assert_eq!(
            find_bytes_short(&miss_hay, &pat),
            expected,
            "miss len={len}"
        );
    }
}

#[test]
fn is_caseless_bmp_matches_unicode_tables_exhaustively() {
    for u in 0u16..=u16::MAX {
        if !is_caseless_bmp(u) {
            continue;
        }
        let ch = char::from_u32(u32::from(u)).expect("caseless BMP must be a valid scalar");
        assert_ne!(ch, 'Σ', "U+{u:04X} must not be Greek capital sigma");
        assert!(
            ch.to_lowercase().eq([ch]),
            "U+{u:04X} ({ch:?}) changes under to_lowercase"
        );
        assert!(
            ch.to_uppercase().eq([ch]),
            "U+{u:04X} ({ch:?}) changes under to_uppercase"
        );
    }
}

#[test]
fn non_ascii_case_shortcut_covers_latin1_utf16_boundaries_and_fuel() {
    let mut engine = crate::Engine::new().expect("engine");
    let script = r#"
        const s = "Cr\u00e8me br\u00fbl\u00e9e \u00e0 la carte \u2014 d\u00e9j\u00e0 vu";
        const lo = "cr\u00e8me br\u00fbl\u00e9e \u00e0 la carte \u2014 d\u00e9j\u00e0 vu";
        const hi = "CR\u00c8ME BR\u00dbL\u00c9E \u00c0 LA CARTE \u2014 D\u00c9J\u00c0 VU";
        let ok = s.toLowerCase() === lo && s.toUpperCase() === hi
            && lo.toLowerCase() === lo && hi.toUpperCase() === hi;
        const latBase = "\u00c0\u00d7\u00de\u00e0\u00f7\u00feAb";
        for (const n of [1, 12, 13, 33, 64, 65, 128, 255, 256, 257]) {
            let x = "";
            while (x.length < n) x += latBase;
            x = x.slice(0, n);
            const xl = x.toLowerCase();
            const xu = x.toUpperCase();
            ok = ok && xl === Reflect.apply(String.prototype.toLowerCase, x, [])
                && xu === Reflect.apply(String.prototype.toUpperCase, x, [])
                && xl.toLowerCase() === xl && xu.toUpperCase() === xu;
        }
        ok = ok && "\u00b5".toUpperCase() === "\u039c"
            && "\u00df".toUpperCase() === "SS"
            && "\u00ff".toUpperCase() === "\u0178"
            && "a\u00df\u2014".toUpperCase() === "ASS\u2014";
        const u16Base = "Cr\u00e8\u2014\u20ac\u6f22\ud55c\u00c0";
        for (const n of [1, 33, 64, 65, 128, 129]) {
            let x = "";
            while (x.length < n) x += u16Base;
            x = x.slice(0, n);
            const xl = x.toLowerCase();
            const xu = x.toUpperCase();
            ok = ok && xl === Reflect.apply(String.prototype.toLowerCase, x, [])
                && xu === Reflect.apply(String.prototype.toUpperCase, x, [])
                && xl.toLowerCase() === xl && xu.toUpperCase() === xu;
        }
        ok = ok && "\u039f\u0394\u03a5\u03a3\u03a3\u0395\u03a5\u03a3".toLowerCase()
                === "\u03bf\u03b4\u03c5\u03c3\u03c3\u03b5\u03c5\u03c2"
            && "\u03a3".toLowerCase() === "\u03c3"
            && "\u212a".toLowerCase() === "k"
            && "\u2126".toLowerCase() === "\u03c9"
            && "A\uD83D\uDE00B".toLowerCase() === "a\uD83D\uDE00b"
            && "A\uD800B".toLowerCase() === "a\uD800b";
        ok;
    "#;
    assert_eq!(engine.eval_script(script).expect("cases"), "true");

    let warm = r#"function spinNonAscii(n) {
        let t = 0;
        const s = "Cr\u00e8me br\u00fbl\u00e9e \u00e0 la carte \u2014 d\u00e9j\u00e0 vu";
        for (let i = 0; i < n; i++) {
            t += s.toLowerCase().length + s.toUpperCase().length;
        }
        return t;
    } spinNonAscii(3);"#;
    engine.eval_script(warm).expect("warm");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spinNonAscii(10)").expect("spin"), "660");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }

    let mut fuel_engine = crate::Engine::new().expect("fuel engine");
    fuel_engine.realm_mut().vm.reset_fuel(50);
    let err = fuel_engine
        .eval_script(
            r#"
            let n = 0;
            const s = "Cr\u00e8me br\u00fbl\u00e9e \u00e0 la carte \u2014 d\u00e9j\u00e0 vu";
            for (let i = 0; i < 1000; i++) n += s.toLowerCase().length;
            n;
            "#,
        )
        .expect_err("fuel");
    assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    fuel_engine.realm_mut().vm.reset_fuel(u64::MAX);

    let mut limited = crate::Engine::new().expect("limited");
    limited.realm_mut().vm.heap.strings.set_max_string_units(12);
    let agree = limited
        .eval_script(
            r#"
            const l = "\u00c0b\u00e0\u00d7\u00fe";
            const w = "Cr\u00e8\u2014\u6f22";
            l.toLowerCase() === Reflect.apply(String.prototype.toLowerCase, l, [])
                && l.toUpperCase() === Reflect.apply(String.prototype.toUpperCase, l, [])
                && w.toLowerCase() === Reflect.apply(String.prototype.toLowerCase, w, [])
                && w.toUpperCase() === Reflect.apply(String.prototype.toUpperCase, w, [])
            "#,
        )
        .expect("agree");
    assert_eq!(agree, "true");
}
