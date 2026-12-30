// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::error::ErrorKind;
use std::sync::Arc;
use alloc::{format, vec};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[test]
fn static_strings_cover_empty_and_single_ascii_bytes() {
    let mut arena = StringArena::new();
    assert_eq!(arena.intern_latin1(b""), StringId::EMPTY);
    assert_eq!(arena.intern_latin1(b"a"), StringId(98));
    assert_eq!(arena.intern_latin1(&[0x00]), StringId(1));
    assert_eq!(arena.intern_latin1(&[0x7F]), StringId(128));
    assert_eq!(arena.intern_utf16(&[u16::from(b'Z')]), StringId(91));
    assert_eq!(arena.len(StringId::EMPTY), 0);
    assert_eq!(arena.len(StringId(98)), 1);
    assert_eq!(arena.as_latin1(StringId(98)), Some(&b"a"[..]));
    assert_eq!(arena.as_latin1(StringId::EMPTY), Some(&b""[..]));
    assert_eq!(arena.code_units(StringId(98)), vec![u16::from(b'a')]);
    assert_eq!(arena.iter_dynamic().count(), 0);
}

#[test]
fn latin1_is_preserved_end_to_end() {
    let mut arena = StringArena::new();
    let id = arena.intern_str("café");
    assert!(!arena.is_utf16(id));
    assert_eq!(arena.as_latin1(id), Some(&[0x63, 0x61, 0x66, 0xE9][..]));
    assert_eq!(arena.as_latin1(id).map(|bytes| bytes[3]), Some(0xE9));
    assert!(arena.eq_str(id, "café"));
    assert_eq!(arena.to_rust_string_lossy(id), "café");
    let utf16 = arena.intern_utf16(&[0x63, 0x61, 0x66, 0xE9]);
    assert!(!arena.is_utf16(utf16));
    assert!(arena.eq_str(utf16, "café"));
}

#[test]
fn utf16_strings_preserve_non_bmp_pairs() {
    let mut arena = StringArena::new();
    let id = arena.intern_str("a😀b");
    assert!(arena.is_utf16(id));
    assert_eq!(arena.len(id), 4);
    assert_eq!(arena.code_units(id), vec![0x61, 0xD83D, 0xDE00, 0x62]);
    assert!(arena.eq_str(id, "a😀b"));
    assert_eq!(arena.as_latin1(id), None);
    assert_eq!(arena.to_rust_string_lossy(id), "a😀b");
}

#[test]
fn lone_surrogates_survive_utf16_slicing_and_ropes() {
    let mut arena = StringArena::new();
    let units = [0xD800, 0x0041, 0xDC00];
    let id = arena.intern_utf16(&units);
    assert!(arena.is_utf16(id));
    assert_eq!(arena.code_units(id), units);
    let high = arena.slice(id, 0, 1);
    assert_eq!(arena.code_units(high), vec![0xD800]);
    let low = arena.slice(id, 2, 1);
    assert_eq!(arena.code_units(low), vec![0xDC00]);
    assert_eq!(arena.as_latin1(high), None);
    assert!(!arena.eq_str(high, "\u{FFFD}"));
    let rope = arena.rope(high, low);
    assert!(arena.is_utf16(rope));
    assert_eq!(arena.code_units(rope), vec![0xD800, 0xDC00]);
    arena.flatten(rope);
    assert_eq!(arena.code_units(rope), vec![0xD800, 0xDC00]);
    assert!(matches!(arena.get(rope), Some(JsStringData::Utf16 { .. })));
    assert_eq!(arena.to_rust_string_lossy(high), "\u{FFFD}");
    assert_eq!(arena.to_rust_string_lossy(rope), "\u{10000}");
}

#[test]
fn indexed_units_follow_slices_and_both_rope_branches_without_flattening() {
    let mut arena = StringArena::new();
    let input = arena.intern_utf16(&[65, 0xd83d, 0xde00, 66]);
    let slice = arena.slice(input, 1, 2);
    let prefix = arena.intern_latin1(b"ab");
    let suffix = arena.intern_latin1(b"z");
    let head = arena.rope(prefix, slice);
    let text = arena.rope(head, suffix);
    let bytes = arena.live_bytes();
    for (i, unit) in [97, 98, 0xd83d, 0xde00, 122].into_iter().enumerate() {
        assert_eq!(arena.code_unit_at(text, i as u32), Some(unit));
    }
    assert_eq!(arena.code_unit_at(slice, 2), None);
    assert_eq!(arena.code_unit_at(text, 5), None);
    assert_eq!(arena.code_unit_at(StringId::EMPTY, 0), None);
    assert_eq!(arena.live_bytes(), bytes);
}

#[test]
fn slices_clamp_and_flatten_to_latin1() {
    let mut arena = StringArena::new();
    let base = arena.intern_latin1(b"hello world");
    let cut = arena.slice(base, 6, 5);
    assert_eq!(arena.len(cut), 5);
    assert!(arena.eq_str(cut, "world"));
    assert_eq!(arena.as_latin1(cut), Some(&b"world"[..]));
    assert_eq!(arena.slice(base, 0, 11), base);
    assert_eq!(arena.slice(base, 11, 4), StringId::EMPTY);
    assert_eq!(arena.slice(base, 3, 0), StringId::EMPTY);
    let clamped = arena.slice(base, 6, 100);
    assert_eq!(arena.len(clamped), 5);
    assert_eq!(arena.as_latin1(clamped), Some(&b"world"[..]));
}

#[test]
fn rope_concatenation_flattens_and_keeps_latin1() {
    let mut arena = StringArena::new();
    let left = arena.intern_latin1(b"ab");
    let right_part = arena.intern_latin1(b"cd");
    let ab = arena.rope(left, right_part);
    assert_eq!(arena.len(ab), 4);
    assert!(!arena.is_utf16(ab));
    let sliced = arena.slice(ab, 1, 2);
    assert!(arena.eq_str(sliced, "bc"));
    assert_eq!(arena.as_latin1(ab), Some(&b"abcd"[..]));
    let with_empty = arena.rope(StringId::EMPTY, ab);
    assert_eq!(with_empty, ab);
    let right = arena.rope(ab, StringId::EMPTY);
    assert_eq!(right, ab);
    let wide_tail = arena.intern_utf16(&[0x0100]);
    let wide = arena.rope(ab, wide_tail);
    assert!(arena.is_utf16(wide));
    assert_eq!(arena.code_units(wide), vec![0x61, 0x62, 0x63, 0x64, 0x0100]);
    let prefix = arena.slice(wide, 0, 2);
    assert_eq!(arena.as_latin1(prefix), Some(&b"ab"[..]));
}

#[test]
fn hashes_are_nonzero_cached_and_content_stable() {
    let mut arena = StringArena::new();
    let first = arena.intern_latin1(b"abc");
    let second = arena.intern_utf16(&[0x0100, 0x0101]);
    let hash = arena.hash_of(first);
    assert_ne!(hash, 0);
    assert_eq!(
        arena.get(first).map(|data| data.known_hash_raw()),
        Some(hash)
    );
    assert_eq!(arena.hash_of(first), hash);
    let second_hash = arena.hash_of(second);
    assert_ne!(second_hash, 0);
    assert_ne!(hash, second_hash);
    let rope = arena.rope(first, second);
    let rope_hash = arena.hash_of(rope);
    assert_ne!(rope_hash, 0);
    assert_eq!(arena.hash_of(rope), rope_hash);
    arena.flatten(rope);
    assert_eq!(arena.hash_of(rope), rope_hash);
    assert_ne!(arena.hash_of(StringId::EMPTY), 0);
}

#[test]
fn try_rope_rejects_lengths_past_the_cap() {
    let mut arena = StringArena::new();
    arena.set_max_string_units(16);
    let mut id = arena.intern_latin1(b"aa");
    for _ in 0..3 {
        id = arena.try_rope(id, id).expect("rope grows");
    }
    assert_eq!(arena.len(id), 16);
    let error = arena.try_rope(id, id).expect_err("overflow");
    assert_eq!(error.kind, ErrorKind::RangeError);
}

#[test]
fn string_children_report_parent_and_rope_edges() {
    let mut arena = StringArena::new();
    let long = vec![b'x'; 200];
    let base = arena.intern_latin1(&long);
    let cut = arena.slice(base, 1, 100);
    assert_eq!(arena.children(cut), [Some(base), None]);
    let joined = arena.rope(base, cut);
    assert_eq!(arena.children(joined), [Some(base), Some(cut)]);
    assert_eq!(arena.children(base), [None, None]);
    assert_eq!(arena.children(StringId(5)), [None, None]);
}

#[test]
fn small_slices_from_large_latin1_strings_do_not_keep_parents_alive() {
    let mut heap = crate::heap::Heap::new();
    let mut last = StringId::EMPTY;
    for _ in 0..1000u32 {
        let parent = heap.alloc_latin1(&vec![0xE9; 1024 * 1024]);
        let slice = heap.strings.slice(parent, 100, 10);
        heap.roots.push(crate::value::Value::from_string(slice));
        crate::gc::collect(&mut heap, &[], &mut crate::host::NoopHostHooks);
        assert!(heap.strings.get(parent).is_none());
        last = slice;
    }
    assert!(heap.live_bytes() < 1024 * 1024);
    assert_eq!(heap.strings.code_units(last), vec![0xE9u16; 10]);
}

#[test]
fn text_built_by_appending_flattens_in_linear_memory() {
    let mut arena = StringArena::new();
    let mut text = arena.intern_latin1(b"start");
    for index in 0..20_000u32 {
        let piece = StringId(1 + 97 + index % 26);
        text = arena.rope(text, piece);
    }
    let ropes = arena.live_bytes();
    assert!(ropes >= 20_000 * size_of::<JsStringData>());
    let units = arena.code_units(text);
    arena.flatten(text);
    assert!(arena.live_bytes() <= ropes + 20_005);
    assert_eq!(arena.code_units(text), units);
    assert_eq!((units.len(), units[5], units[30]), (20_005, 97, 122));
    assert_eq!(arena.as_latin1(text).map(<[u8]>::len), Some(20_005));
}

#[test]
fn doubled_ropes_keep_their_order() {
    let mut arena = StringArena::new();
    let ab = arena.intern_latin1(b"ab");
    let twice = arena.rope(ab, ab);
    let tail = arena.rope(twice, StringId(1 + 99));
    let nested = arena.rope(tail, tail);
    let whole = arena.rope(twice, nested);
    let expected = "ababababcababc";
    assert_eq!(arena.to_rust_string_lossy(whole), expected);
    arena.flatten(whole);
    assert_eq!(arena.to_rust_string_lossy(whole), expected);
    assert_eq!(arena.children(nested), [Some(tail), Some(tail)]);
}

#[test]
fn live_bytes_tracks_payloads_through_flatten_and_sweep() {
    use crate::gc::collect;
    use crate::heap::Heap;
    use crate::host::NoopHostHooks;
    use crate::value::Value;

    let mut heap = Heap::new();
    let kept = heap.alloc_latin1(b"keep");
    let big = heap.alloc_latin1(&vec![b'x'; 30_000]);
    heap.roots.push(Value::from_string(kept));
    heap.roots.push(Value::from_string(big));
    let rope = heap.strings.rope(kept, big);
    heap.strings.flatten(rope);
    assert_eq!(heap.strings.live_bytes(), 4 + 30_000 + 30_004);
    let slots = 3 * size_of::<Option<JsStringData>>();
    assert_eq!(heap.live_bytes(), heap.strings.live_bytes() + slots);
    while heap.roots.pop().is_some() {}
    let mut hooks = NoopHostHooks;
    collect(&mut heap, &[], &mut hooks);
    assert!(heap.strings.get(big).is_none());
    assert_eq!(heap.strings.live_bytes(), 0);
    assert_eq!(heap.live_bytes(), 0);
}

#[test]
fn indexing_a_deep_rope_flattens_it_once() {
    let mut arena = StringArena::new();
    let mut text = arena.intern_latin1(b"ab");
    for index in 0..500u32 {
        text = arena.rope(text, StringId(1 + 97 + index % 26));
    }
    assert_eq!(arena.code_unit_for_index(text, 501), Some(97 + 499 % 26));
    assert!(matches!(arena.get(text), Some(JsStringData::Rope { .. })));
    assert_eq!(arena.code_unit_for_index(text, 0), Some(97));
    assert!(matches!(
        arena.get(text),
        Some(JsStringData::AsciiLong { .. })
    ));
    assert_eq!(arena.code_unit_for_index(text, 502), None);
}

#[test]
fn latin1_text_that_looks_like_utf8_keeps_its_units() {
    let source = r#"
        var s = '\u00c3\u00a9', sticky = /./g, out = [];
        sticky.lastIndex = 1;
        out.push(s.length, /\u00e9/.test(s), /\u00c3\u00a9/.test(s), s.replace(/./g, 'x'));
        out.push(sticky.exec(s)[0] === '\u00a9', /./.test(s.slice(0, 1)), /./.test(s.slice(1)));
        out.push(s.split('').length, JSON.stringify(s).length, s === '\u00e9');
        out.join()
    "#;
    assert_eq!(
        crate::eval_fresh(source).unwrap(),
        "2,false,true,xx,true,true,true,2,4,false"
    );
}

#[test]
fn shared_eval_source_promotes_once_and_preserves_reads() {
    let mut arena = StringArena::new();
    let body = "function f() { return 1234567890; }";
    let id = arena.intern_str(body);
    assert!(matches!(
        arena.get(id),
        Some(JsStringData::AsciiLong { .. })
    ));
    let bytes_before = arena.live_bytes();
    assert_eq!(bytes_before, body.len());
    let (first, decode) = arena.share_eval_source(id);
    assert!(!decode);
    assert!(matches!(first, EvalSource::Shared(_)));
    assert_eq!(first.as_str(), body);
    assert!(arena.is_shared(id));
    assert_eq!(arena.live_bytes(), bytes_before);
    let EvalSource::Shared(first_arc) = &first else {
        unreachable!("promoted");
    };
    assert_eq!(Arc::strong_count(first_arc), 2);
    let (second, decode) = arena.share_eval_source(id);
    assert!(!decode);
    assert!(matches!(second, EvalSource::Shared(_)));
    assert_eq!(second.as_str(), body);
    let EvalSource::Shared(second_arc) = &second else {
        unreachable!("promoted");
    };
    assert!(Arc::ptr_eq(first_arc, second_arc));
    assert_eq!(Arc::strong_count(first_arc), 3);
    let short_id = arena.intern_str("1 + 2");
    let (short, decode) = arena.share_eval_source(short_id);
    assert!(!decode);
    assert!(matches!(short, EvalSource::Owned(_)));
    assert_eq!(short.as_str(), "1 + 2");
    assert!(matches!(
        arena.get(short_id),
        Some(JsStringData::AsciiShort { .. })
    ));
    assert!(!arena.is_shared(short_id));
    let sub = arena.slice_view(id, 0, 20);
    let (sub_text, decode) = arena.share_eval_source(sub);
    assert!(!decode);
    assert!(matches!(sub_text, EvalSource::Owned(_)));
    assert_eq!(sub_text.as_str(), &body[..20]);
    assert_eq!(arena.len(id), 35);
    assert_eq!(arena.ascii_text(id), Some(body));
    assert_eq!(arena.code_unit_at(id, 0), Some(u16::from(b'f')));
    assert_eq!(arena.to_rust_string_lossy(id), body);
    assert_eq!(arena.as_latin1(id), Some(body.as_bytes()));
    let taken = arena.take_parse_text(id);
    assert_eq!(taken.as_str(), body);
    arena.restore_parse_text(taken);
    assert_eq!(arena.to_rust_string_lossy(id), body);
    let script = r#"
        var code = "var shared = 'function f() { return 1234567890; }'";
        eval(code);
        var equal = ["var shared = ", "'", "function f() { return 1234567890; }", "'"].join("");
        var map1 = new Map([[code, 42]]);
        var map2 = new Map([[equal, 43]]);
        var obj1 = {};
        obj1[code] = 7;
        var obj2 = {};
        obj2[equal] = 8;
        var joined = code + "x";
        [
            code === equal,
            equal === code,
            map1.get(equal) === 42,
            map2.get(code) === 43,
            obj1[equal] === 7,
            obj2[code] === 8,
            joined.length === code.length + 1,
            code.slice(-2) === "}'",
            joined.slice(-2) === "'x",
            joined.charCodeAt(joined.length - 2) === 39,
        ].every(Boolean)
    "#;
    assert_eq!(crate::eval_fresh(script).unwrap(), "true");
}

#[test]
fn iterating_appended_text_flattens_it_once() {
    let source = "var s = '', n = 0; for (let i = 0; i < 20000; i++) s += i % 7 ? 'a' : '\\u{1F600}'; \
                  for (let c of s) n += c.length; [n, s.length, [...s].length].join()";
    assert_eq!(crate::eval_fresh(source).unwrap(), "22858,22858,20000");
}

#[test]
fn take_and_restore_parse_text_at_short_boundary() {
    let mut arena = StringArena::new();
    for text in ["0123456789ab", "0123456789abc"] {
        let id = arena.intern_str(text);
        let live_before = arena.live_bytes();
        let taken = arena.take_parse_text(id);
        assert_eq!(taken.as_str(), text);
        arena.restore_parse_text(taken);
        assert_eq!(arena.to_rust_string_lossy(id), text);
        assert_eq!(arena.live_bytes(), live_before);
    }
}

#[test]
fn switch_table_matches_short_and_long_dynamic_strings() {
    let source = r#"
        function pick(s) {
          switch (s) {
            case "a": return 1;
            case "ab": return 2;
            case "abcd": return 4;
            case "abcde": return 5;
            case "0123456789ab": return 12;
            case "0123456789abc": return 13;
            default: return 0;
          }
        }
        [
          pick("a"), pick("ab"), pick("ab" + "cd"), pick("ab" + "cde"),
          pick("012345" + "6789ab"), pick("012345" + "6789abc"), pick("miss")
        ].join(",")
    "#;
    assert_eq!(crate::eval_fresh(source).unwrap(), "1,2,4,5,12,13,0");
}

#[test]
fn short_cmp_and_eq_handle_nuls_prefixes_and_representations() {
    let mut arena = StringArena::new();
    let mut ids = Vec::new();
    for text in [
        "",
        "\0",
        "\0\0",
        "a",
        "a\0",
        "a\0b",
        "ab",
        "abcdefgh",
        "abcdefgh\0",
        "abcdefgh\0a",
        "abcdefghijk",
        "abcdefghijkl",
        "abcdefghijklm",
    ] {
        ids.push(arena.intern_str(text));
    }
    ids.push(arena.intern_known_ascii(b"abcdefghijklm"));
    ids.push(arena.intern_latin1(b"a\xe9"));
    ids.push(arena.intern_utf16(&[0x61, 0x03b1]));
    let base = arena.intern_str("xxabcyy");
    ids.push(arena.slice_view(base, 2, 3));
    let ab = arena.intern_str("ab");
    let c = arena.intern_str("c");
    ids.push(arena.rope(ab, c));
    let units: Vec<Vec<u16>> = ids.iter().map(|&id| arena.code_units(id)).collect();
    for (i, &a) in ids.iter().enumerate() {
        for (j, &b) in ids.iter().enumerate() {
            let expected = units[i].cmp(&units[j]);
            assert_eq!(arena.compare(a, b), expected, "{a:?} <=> {b:?}");
            assert_eq!(
                arena.same_text(a, b),
                units[i] == units[j],
                "{a:?} == {b:?}"
            );
        }
    }
}

#[test]
fn join_add_fast_and_short_template_cover_copy_boundaries_and_numbers() {
    use crate::value::Value;

    let mut arena = StringArena::new();
    let prefix = Value::from_string(arena.intern_str("pre"));
    let suffix = Value::from_string(arena.intern_str("suf"));
    for len in [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 12, 13, 15, 16, 17, 32] {
        let part_text: String = (0..len)
            .map(|index| char::from(b'a' + (index % 26) as u8))
            .collect();
        let part = Value::from_string(arena.intern_str(&part_text));
        let parts = [prefix, part, suffix];
        let expected = format!("pre{part_text}suf");
        let joined = arena.join_add_fast(&parts).expect("join_add_fast");
        let template = arena.short_template(&parts).expect("short_template");
        for id in [joined, template] {
            assert!(arena.is_ascii(id), "len {len}");
            assert_eq!(
                arena.ascii_bytes(id),
                Some(expected.as_bytes()),
                "len {len}"
            );
            assert_eq!(arena.to_rust_string_lossy(id), expected, "len {len}");
        }
    }
    let numbers = [
        (Value::from_i32(0), "0"),
        (Value::from_i32(9), "9"),
        (Value::from_i32(10), "10"),
        (Value::from_i32(99), "99"),
        (Value::from_i32(100), "100"),
        (Value::from_i32(999), "999"),
        (Value::from_i32(1000), "1000"),
        (Value::from_i32(9999), "9999"),
        (Value::from_i32(10000), "10000"),
        (Value::from_i32(-1), "-1"),
        (Value::from_i32(-99), "-99"),
        (Value::from_i32(-10000), "-10000"),
        (Value::from_i32(i32::MAX), "2147483647"),
        (Value::from_i32(i32::MIN), "-2147483648"),
        (Value::from_f64(-0.0), "0"),
        (Value::from_f64(1.5), "1.5"),
        (Value::from_f64(f64::NAN), "NaN"),
        (Value::from_f64(f64::INFINITY), "Infinity"),
        (Value::TRUE, "true"),
        (Value::FALSE, "false"),
        (Value::NULL, "null"),
        (Value::UNDEFINED, "undefined"),
    ];
    for (value, expected) in numbers {
        let parts = [value];
        let joined = arena.join_add_fast(&parts).expect("join number");
        let template = arena.short_template(&parts).expect("template number");
        for id in [joined, template] {
            assert_eq!(arena.to_rust_string_lossy(id), expected);
        }
    }
    for number in 0..=105 {
        let id = arena
            .primitive_text(Value::from_i32(number))
            .expect("primitive int");
        assert_eq!(arena.to_rust_string_lossy(id), number.to_string());
    }
    assert_eq!(
        arena.primitive_text(Value::from_i32(42)),
        arena.primitive_text(Value::from_i32(42))
    );
}

#[test]
fn string_compare_and_concat_js_semantics_and_fuel() {
    let script = r#"JSON.stringify([
      "a" < "a\0",
      "a\0" < "ab",
      "\0" > "",
      "a\0b" > "a",
      "a\0" == "a",
      "a\0" === "a\0",
      ("hello" + " " + "world" + "!") === "hello world!",
      ("hello" + " " + "world" + "!") < "hello world\"",
      ("hello" + " " + "world" + "!") > "hello world ",
      (() => { let r = ""; if ("a" < "a\0") r += "1"; if ("a\0" <= "a\0") r += "2"; if ("ab" > "a\0") r += "3"; if ("a\0" >= "a") r += "4"; if ("a\0" == ("a" + "\0")) r += "5"; return r; })(),
      (() => { let s = "a"; for (let i = 0; i < 15; i++) s += String.fromCharCode(98 + i); return s; })(),
      (() => { const m = new Map(); for (let i = 0; i < 20; i++) m.set("k" + i, i); return m.get(("k" + 15).slice(0)) + ":" + m.has("missing") + ":" + m.has(`k${7}`); })(),
    ])"#;
    assert_eq!(
        crate::eval_fresh(script).as_deref(),
        Ok(concat!(
            r#"[true,true,true,true,false,true,true,true,true,"12345","#,
            r#""abcdefghijklmnop","15:false:true"]"#
        ))
    );
    for source in ["if (a < b) 1; else 0", "a < b", "if (a == b) 1; else 0"] {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("var a = 'x'.repeat(4096), b = 'y'.repeat(4096); 0")
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(10);
        let error = engine.eval_script(source).expect_err("fuel");
        assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
    }
}

#[test]
fn shared_eval_slots_reuse_freed_indices() {
    let mut arena = StringArena::new();
    let texts = [
        "function first() { return 1111111111; }",
        "function second() { return 2222222222; }",
        "function third() { return 3333333333; }",
    ];
    let ids: Vec<_> = texts.iter().map(|text| arena.intern_str(text)).collect();
    for (id, text) in ids.iter().zip(texts) {
        let (source, decode) = arena.share_eval_source(*id);
        assert!(!decode);
        assert!(matches!(source, EvalSource::Shared(_)));
        assert_eq!(source.as_str(), text);
    }
    assert_eq!(arena.shared.len(), 3);
    arena.free_dynamic(ids[0]);
    arena.free_dynamic(ids[2]);
    assert!(arena.shared.len() <= 3);
    let more = [
        "function fourth() { return 4444444444; }",
        "function fifth() { return 5555555555; }",
    ];
    let more_ids: Vec<_> = more.iter().map(|text| arena.intern_str(text)).collect();
    for (id, text) in more_ids.iter().zip(more) {
        let (source, decode) = arena.share_eval_source(*id);
        assert!(!decode);
        assert_eq!(source.as_str(), text);
    }
    assert!(arena.shared.len() <= 3);
    let (live, decode) = arena.share_eval_source(ids[1]);
    assert!(!decode);
    assert_eq!(live.as_str(), texts[1]);
    for (id, text) in more_ids.iter().zip(more) {
        assert_eq!(arena.ascii_text(*id), Some(text));
        let (source, decode) = arena.share_eval_source(*id);
        assert!(!decode);
        assert_eq!(source.as_str(), text);
    }
}

#[test]
fn alloc_short_words_handles_static_short_and_reused_slots() {
    let mut arena = StringArena::new();
    assert_eq!(arena.alloc_short_words(0, 0, 0), StringId::EMPTY);
    let a = StringId(1 + u32::from(b'a'));
    let b = StringId(1 + u32::from(b'b'));
    assert_eq!(arena.alloc_short_words(u64::from(b'a'), 0, 1), a);
    assert_eq!(arena.iter_dynamic().count(), 0);
    for text in ["ab", "12345678", "123456789", "hello world", "0123456789ab"] {
        let mut buf = [0u8; SHORT_ASCII];
        buf[..text.len()].copy_from_slice(text.as_bytes());
        let w0 = u64::from_le_bytes(buf[..8].try_into().expect("w0"));
        let w1 = u64::from_le_bytes([buf[8], buf[9], buf[10], buf[11], 0, 0, 0, 0]);
        let id = arena.alloc_short_words(w0, w1, text.len() as u8);
        assert_eq!(arena.ascii_text(id), Some(text));
        assert!(matches!(
            arena.get(id),
            Some(JsStringData::AsciiShort { .. })
        ));
    }
    let mut reuse = StringArena::new();
    let rope = reuse.rope(a, b);
    let rope_raw = StringArena::raw(rope).expect("dynamic");
    assert!(reuse.compound.contains(rope_raw));
    reuse.dynamic.begin_collection(true, |_, _| {});
    assert_eq!(reuse.sweep(true, drop), 1);
    assert!(reuse.compound.contains(rope_raw));
    let w0 = u64::from_le_bytes(*b"hello wo");
    let w1 = u64::from_le_bytes(*b"rld\0\0\0\0\0");
    let reused = reuse.alloc_short_words(w0, w1, 11);
    assert_eq!(reused, rope);
    assert_eq!(reuse.ascii_text(reused), Some("hello world"));
    assert!(!reuse.compound.contains(rope_raw));
}

#[test]
fn rope_streaming_hash_and_limit_flatten() {
    let mut arena = StringArena::new();
    let ab = arena.intern_latin1(b"ab");
    let cd = arena.intern_latin1(b"cd");
    let rope = arena.rope(ab, cd);
    let flat = arena.intern_latin1(b"abcd");
    let other = arena.intern_latin1(b"abce");
    let expected = arena.hash_of(flat);
    assert_eq!(arena.stream_hash(rope), expected);
    assert!(matches!(arena.get(rope), Some(JsStringData::Rope { .. })));
    assert!(arena.same_text(rope, flat));
    assert!(!arena.same_text(rope, other));
    assert_eq!(arena.compare(rope, flat), std::cmp::Ordering::Equal);
    assert_eq!(arena.compare(rope, other), std::cmp::Ordering::Less);
    assert_eq!(arena.try_hash_of(rope).expect("hash"), expected);
    assert_eq!(arena.code_units(rope), vec![97, 98, 99, 100]);
    arena.try_flatten(rope).expect("flattens");
    assert_eq!(arena.as_latin1(rope), Some(&b"abcd"[..]));
    arena.set_max_string_units(16);
    let mut huge = arena.intern_latin1(b"ab");
    for _ in 0..3 {
        huge = arena.try_rope(huge, huge).expect("rope grows");
    }
    assert_eq!(arena.len(huge), 16);
    let huge_flat = arena.intern_latin1(b"abababababababab");
    assert_eq!(
        arena.try_hash_of(huge).expect("hash"),
        arena.hash_of(huge_flat)
    );
    {
        let text = arena.try_read(huge).expect("read");
        assert_eq!(
            text.units().as_ref(),
            &[
                97u16, 98, 97, 98, 97, 98, 97, 98, 97, 98, 97, 98, 97, 98, 97, 98
            ]
        );
    }
    {
        let (left, right) = arena.try_read_pair(huge, flat).expect("read pair");
        assert_eq!(left.len(), 16);
        assert_eq!(right.units().as_ref(), &[97u16, 98, 99, 100]);
    }
    arena.try_flatten(huge).expect("flattens");
    assert_eq!(arena.as_latin1(huge), Some(&b"abababababababab"[..]));
}

#[test]
fn text_builder_budget_and_doubled_rope_pieces() {
    let mut arena = StringArena::new();
    assert!(matches!(
        TextBuilder::try_with_capacity(MAX_STRING_UNITS as usize + 1),
        Err(err) if err.kind == ErrorKind::RangeError
    ));
    let leaf = arena.intern_latin1(b"ab");
    let twice = arena.rope(leaf, leaf);
    let four = arena.rope(twice, twice);
    let mut builder = TextBuilder::try_with_capacity(4).expect("small builder");
    builder.try_push_string(&arena, four).expect("doubled rope");
    builder
        .try_push_text(Text::Utf16(&[0x20AC]))
        .expect("widens");
    let id = builder.try_finish(&mut arena).expect("finish");
    assert_eq!(
        arena.code_units(id),
        vec![97, 98, 97, 98, 97, 98, 97, 98, 0x20AC]
    );
}

#[test]
fn small_slice_copy_predicate_handles_large_u32_boundaries() {
    assert!(!should_copy_small_slice(0, 0));
    assert!(!should_copy_small_slice(64, 1));
    assert!(should_copy_small_slice(65, 63));
    assert!(!should_copy_small_slice(65, 64));
    assert!(!should_copy_small_slice(1024, 64));
    assert!(should_copy_small_slice(1025, 64));
    assert!(!should_copy_small_slice(MAX_STRING_UNITS, 1 << 28));
    assert!(!should_copy_small_slice(MAX_STRING_UNITS, (1 << 28) + 1));
    assert!(!should_copy_small_slice(
        MAX_STRING_UNITS,
        MAX_STRING_UNITS - 1
    ));
    assert!(should_copy_small_slice(
        MAX_STRING_UNITS,
        (MAX_STRING_UNITS - 1) / 16
    ));
    assert!(!should_copy_small_slice(
        MAX_STRING_UNITS,
        (MAX_STRING_UNITS - 1) / 16 + 1
    ));
    assert!(!should_copy_small_slice(u32::MAX, 1 << 28));
    assert!(should_copy_small_slice(u32::MAX, (1 << 28) - 1));
}

#[test]
fn small_slice_copy_from_latin1_sets_exact_ascii_flag() {
    let mut arena = StringArena::new();
    let mut bytes = vec![0xE9u8];
    bytes.extend_from_slice(&[b'a'; 199]);
    let parent = arena.intern_latin1(&bytes);
    assert!(!arena.is_ascii(parent));
    let outer = arena.slice_view(parent, 0, 180);
    for (id, len) in [
        (arena.slice(parent, 1, 20), 20),
        (arena.slice(parent, 1, 8), 8),
        (arena.slice(outer, 1, 20), 20),
    ] {
        assert!(arena.is_ascii(id));
        assert_eq!(arena.as_latin1(id), Some(&vec![b'a'; len][..]));
    }
    for id in [arena.slice(parent, 0, 20), arena.slice(outer, 0, 20)] {
        assert!(!arena.is_ascii(id));
        assert_eq!(arena.code_units(id)[0], 0xE9);
    }
}
