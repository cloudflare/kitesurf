// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cmp::Ordering;

use super::*;
use crate::string::{Text, TextView};
use crate::value::StringId;

#[test]
fn intern_str_and_intern_utf16_pack_mostly_latin1_and_preserve_surrogates() {
    let mut arena = StringArena::new();
    let src = "a".repeat(100)
        + "\u{20AC}"
        + &"a".repeat(1946)
        + "\u{1F600}"
        + &"a".repeat(2051)
        + "\u{00E9}"
        + &"a".repeat(8187);
    let expected: Vec<u16> = src.encode_utf16().collect();
    assert_eq!(expected.len(), 12288);
    let from_str = arena.intern_str(&src);
    let from_u16 = arena.intern_utf16(&expected);
    for id in [from_str, from_u16] {
        assert!(matches!(
            arena.get(id).map(|data| &data.kind),
            Some(StringKind::Slice { parent, .. }) if *parent == WIDE_PARENT
        ));
        assert_eq!(arena.len(id), 12288);
        assert!(arena.is_utf16(id));
        assert!(!arena.is_ascii(id));
        assert_eq!(arena.code_units(id), expected);
        assert_eq!(arena.unit_at(id, 100), Some(0x20AC));
        assert_eq!(arena.unit_at(id, 2047), Some(0xD83D));
        assert_eq!(arena.unit_at(id, 2048), Some(0xDE00));
        assert_eq!(arena.unit_at(id, 4100), Some(0x00E9));
        assert_eq!(arena.unit_at(id, 12288), None);
    }
    assert!(arena.same_text(from_str, from_u16));
    let expected_hash = super::super::hash_units(&expected);
    assert_eq!(arena.hash_of(from_str), expected_hash);
    assert_eq!(arena.hash_of(from_u16), expected_hash);
}

#[test]
fn mostly_wide_and_all_latin1_stay_in_canonical_kinds() {
    let mut arena = StringArena::new();
    let wide = arena.intern_str(&"\u{3042}".repeat(5000));
    assert!(matches!(
        arena.get(wide).map(|data| &data.kind),
        Some(StringKind::Utf16(_))
    ));
    let wide_u16 = arena.intern_utf16(&[0x3042; 5000]);
    assert!(matches!(
        arena.get(wide_u16).map(|data| &data.kind),
        Some(StringKind::Utf16(_))
    ));
    let latin = arena.intern_str(&"\u{00E9}".repeat(5000));
    assert!(matches!(
        arena.get(latin).map(|data| &data.kind),
        Some(StringKind::Latin1(_))
    ));
    let mixed = arena.intern_str(&("\u{20AC}".to_owned() + &"a".repeat(3000)));
    assert!(matches!(
        arena.get(mixed).map(|data| &data.kind),
        Some(StringKind::Utf16(_))
    ));
    assert!(arena.wide.is_none());
}

#[test]
fn text_eq_text_and_compare_reject_prefix_length_mismatch() {
    let mut arena = StringArena::new();
    let wide = arena.intern_str(&("a".repeat(5999) + "\u{20AC}"));
    let prefix_ascii = arena.intern_str(&"a".repeat(100));
    let prefix_u16 = arena.intern_utf16(&[b'a' as u16; 100]);
    let wt = arena.text(wide).expect("wide text");
    let pa = arena.text(prefix_ascii).expect("ascii text");
    let pu = arena.text(prefix_u16).expect("u16 text");
    assert!(matches!(wt, Text::Wide(_)));
    assert!(!wt.eq_text(pa));
    assert!(!pa.eq_text(wt));
    assert!(!wt.eq_text(pu));
    assert!(!pu.eq_text(wt));
    assert!(!arena.same_text(wide, prefix_ascii));
    assert_eq!(arena.compare(wide, prefix_ascii), Ordering::Greater);
    assert_eq!(arena.compare(prefix_ascii, wide), Ordering::Less);
    assert_eq!(arena.compare(wide, wide), Ordering::Equal);
}

#[test]
fn slices_narrow_small_copies_and_share_large_views_without_flattening() {
    let mut arena = StringArena::new();
    let wide =
        arena.intern_str(&("a".repeat(4000) + "hello_token" + &"b".repeat(4180) + "\u{20AC}"));
    assert_eq!(arena.len(wide), 8192);
    let small = arena.slice(wide, 4000, 11);
    assert!(arena.eq_str(small, "hello_token"));
    assert!(arena.is_ascii(small));
    assert!(matches!(
        arena.get(small).map(|data| &data.kind),
        Some(StringKind::Ascii(_))
    ));
    let single = arena.slice(wide, 4000, 1);
    assert_eq!(single, StringId(u32::from(b'h') + 1));
    let crossing = arena.slice(wide, 2044, 8);
    assert!(arena.eq_str(crossing, "aaaaaaaa"));
    assert!(arena.is_ascii(crossing));
    let tail = arena.slice(wide, 8188, 4);
    assert_eq!(
        arena.code_units(tail),
        vec![b'b' as u16, b'b' as u16, b'b' as u16, 0x20AC]
    );
    let big = arena.slice(wide, 1000, 5000);
    assert!(matches!(
        arena.get(big).map(|data| &data.kind),
        Some(StringKind::Slice { parent, start, len })
            if *parent == wide && *start == 1000 && *len == 5000
    ));
    assert_eq!(arena.unit_at(big, 3000), Some(u16::from(b'h')));
    let inner = arena.slice(big, 3000, 11);
    assert!(arena.eq_str(inner, "hello_token"));
    let Some(Text::Wide(slice)) = arena.text(big) else {
        panic!("big slice should be wide");
    };
    assert_eq!(slice.find_latin1(0, b"hello_token"), Some(Some(3000)));
    assert_eq!(slice.find_latin1(2999, b"hello_token"), Some(Some(3000)));
    assert_eq!(slice.rfind_latin1(5000, b"hello_token"), Some(Some(3000)));
}

#[test]
fn gc_sweep_frees_wide_store_and_drops_view_cache() {
    let mut arena = StringArena::new();
    let id = arena.intern_str(&("a".repeat(6000) + "\u{20AC}"));
    assert!(arena.wide.is_some());
    assert!(arena.with_view(id, false, |view| {
        matches!(view, TextView::Wide(units) if units.len() == 6001)
    }));
    assert!(!arena.view_is_empty());
    arena.dynamic.begin_collection(true, |_, _| {});
    arena.settle(id);
    arena.sweep(true, drop);
    assert!(arena.get(id).is_some());
    assert!(arena.wide.is_some());
    assert!(arena.view_is_empty());
    arena.dynamic.begin_collection(true, |_, _| {});
    arena.sweep(true, drop);
    assert!(arena.get(id).is_none());
    assert!(arena.wide.is_none());
}

#[test]
fn js_operations_on_wide_blocks_match_flat_utf16() {
    let source = r#"
        const s = "a".repeat(2047) + "\uD83D\uDE00" + "b".repeat(2040) + "needle" + "c".repeat(2000) + "\u20AC  ";
        const j = JSON.parse(JSON.stringify(s));
        [
            s.length,
            s.charCodeAt(2047),
            s.charCodeAt(2048),
            s.codePointAt(2047),
            s[4089],
            s.indexOf("needle"),
            s.indexOf("needle", 4089),
            s.indexOf("needle", 4090),
            s.lastIndexOf("needle"),
            s.lastIndexOf("b"),
            s.includes("needle"),
            s.startsWith("aaa"),
            s.endsWith("\u20AC  "),
            s.trim().length,
            s.slice(4089, 4095),
            /needle/.exec(s).index,
            j === s,
            j.indexOf("needle"),
            [s, "b"].sort()[0] === s,
        ].join("|")
    "#;
    assert_eq!(
        crate::eval_fresh(source).expect("eval"),
        "6098|55357|56832|128512|n|4089|4089|-1|4089|4088|true|true|true|6096|needle|4089|true|4089|true"
    );
}
