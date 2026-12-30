// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::ErrorKind;
use crate::string::MAX_STRING_UNITS;

fn samples(arena: &mut StringArena) -> Vec<StringId> {
    let ascii = arena.intern_latin1(b"some ascii text");
    let latin = arena.intern_latin1(b"caf\xE9 \xC3\xA9");
    let wide = arena.intern_utf16(&[0x61, 0x3B1, 0xD83D, 0xDE00, 0x62]);
    let cut = arena.slice(ascii, 5, 5);
    let lead = arena.slice(wide, 2, 1);
    let trail = arena.slice(wide, 3, 1);
    let rope = arena.rope(cut, latin);
    let twice = arena.rope(rope, rope);
    let mixed = arena.rope(wide, twice);
    let one = arena.intern_latin1(b"\xE9");
    let long = arena.intern_latin1(&[b'x'; 300]);
    let letter = arena.unit_text(0x7A);
    vec![
        StringId::EMPTY,
        letter,
        one,
        ascii,
        latin,
        wide,
        cut,
        lead,
        trail,
        rope,
        twice,
        mixed,
        long,
    ]
}

fn is_flat(arena: &StringArena, id: StringId) -> bool {
    matches!(arena.pending_of(id), Pending::None)
}

#[test]
fn joined_text_has_the_units_of_both_sides() {
    let mut arena = StringArena::new();
    let samples = samples(&mut arena);
    for &left in &samples {
        for &right in &samples {
            let mut units = arena.code_units(left);
            units.extend(arena.code_units(right));
            let text = arena.concat(left, right).expect("short enough");
            assert_eq!(arena.code_units(text), units);
            let short = units.len() <= SHORT_CONCAT as usize;
            let copied = !arena.is_empty(left) && !arena.is_empty(right);
            assert!(!copied || is_flat(&arena, text) == short);
            arena.flatten(text);
            assert_eq!(arena.code_units(text), units);
            let same = arena.intern_utf16(&units);
            assert_eq!(arena.hash_of(text), arena.hash_of(same));
            assert_eq!(
                arena.to_rust_string_lossy(text),
                String::from_utf16_lossy(&units)
            );
        }
    }
}

#[test]
fn short_ascii_concat_and_i32_primitive_text_reuse_cache() {
    let mut arena = StringArena::new();
    let before = arena.iter_dynamic().count();
    let five = arena.primitive_text(Value::from_i32(5)).expect("digit");
    assert_eq!(five, StringId(1 + u32::from(b'5')));
    assert_eq!(arena.iter_dynamic().count(), before);
    let forty_two = arena.primitive_text(Value::from_i32(42)).expect("int");
    assert_eq!(arena.primitive_text(Value::from_i32(42)), Some(forty_two));
    assert_eq!(arena.to_rust_string_lossy(forty_two), "42");
    let minus_one = arena.primitive_text(Value::from_i32(-1)).expect("negative");
    assert_eq!(arena.primitive_text(Value::from_i32(-1)), Some(minus_one));
    assert_eq!(arena.to_rust_string_lossy(minus_one), "-1");
    let min = arena
        .primitive_text(Value::from_i32(i32::MIN))
        .expect("min");
    assert_eq!(arena.to_rust_string_lossy(min), "-2147483648");
    assert!(matches!(
        arena.get(min),
        Some(JsStringData::AsciiShort { .. })
    ));
    let zero = StringId(1 + u32::from(b'0'));
    let joined = arena.concat(zero, five).expect("short");
    assert_eq!(arena.concat(zero, five), Ok(joined));
    assert_eq!(arena.to_rust_string_lossy(joined), "05");
    let date = arena.intern_latin1(b"2007-01-");
    let day = arena.intern_latin1(b"01");
    let date = arena.concat(date, day).expect("date");
    assert_eq!(arena.to_rust_string_lossy(date), "2007-01-01");
    assert!(matches!(
        arena.get(date),
        Some(JsStringData::AsciiShort { .. })
    ));
    let a = arena.intern_latin1(b"a");
    assert_eq!(arena.concat(StringId::EMPTY, a), Ok(a));
    assert_eq!(arena.concat(a, StringId::EMPTY), Ok(a));
    let left = arena.intern_latin1(b"1234567");
    let right = arena.intern_latin1(b"890123");
    let long = arena.concat(left, right).expect("rope");
    assert!(matches!(arena.pending_of(long), Pending::Rope(..)));
    assert_eq!(arena.to_rust_string_lossy(long), "1234567890123");
    let latin = arena.intern_latin1(b"\xE9");
    let latin = arena.concat(latin, a).expect("latin1");
    assert_eq!(arena.code_units(latin), vec![0xE9, 0x61]);
    let wide = arena.intern_utf16(&[0x20AC]);
    let wide = arena.concat(wide, a).expect("utf16");
    assert_eq!(arena.code_units(wide), vec![0x20AC, 0x61]);
    let base = arena.intern_latin1(b"xxabcyy");
    let cut = arena.slice(base, 2, 3);
    let suffix = arena.intern_latin1(b"d");
    let cut = arena.concat(cut, suffix).expect("slice");
    assert_eq!(arena.code_units(cut), b"abcd".map(u16::from).to_vec());
}

#[test]
fn text_with_an_empty_side_is_the_other_side() {
    let mut arena = StringArena::new();
    for id in samples(&mut arena) {
        assert_eq!(arena.concat(StringId::EMPTY, id), Ok(id));
        assert_eq!(arena.concat(id, StringId::EMPTY), Ok(id));
    }
}

#[test]
fn joined_text_keeps_the_length_limit() {
    let mut arena = StringArena::new();
    arena.set_max_string_units(32);
    let mut text = arena.intern_latin1(b"0123456789abcdef");
    while arena.len(text) < 32 {
        text = arena.concat(text, text).expect("within the limit");
    }
    let digit = Value::from_i32(7);
    let value = Value::from_string(text);
    for (left, right) in [(value, digit), (digit, value), (value, value)] {
        let result = arena.add_primitives(left, right).expect("primitives");
        assert_eq!(result.expect_err("too long").kind, ErrorKind::RangeError);
    }
}

#[test]
fn values_that_can_run_code_are_not_joined() {
    let mut arena = StringArena::new();
    let text = Value::from_string(arena.intern_latin1(b"text"));
    let object = Value::from_object(crate::value::ObjectId::from_raw(1).expect("id"));
    let symbol = Value::from_symbol(crate::value::SymbolId(40));
    for other in [object, symbol, Value::EMPTY] {
        assert!(arena.add_primitives(text, other).is_none());
        assert!(arena.add_primitives(other, text).is_none());
        assert!(arena.short_template(&[text, other]).is_none());
        assert!(arena.primitive_text(other).is_none());
    }
    let numbers = arena.add_primitives(Value::from_i32(1), Value::from_i32(2));
    assert!(numbers.is_none());
}

#[test]
fn templates_copy_short_parts_and_leave_long_ones() {
    let mut arena = StringArena::new();
    let open = Value::from_string(arena.intern_latin1(b"<"));
    let wide = Value::from_string(arena.intern_utf16(&[0x3B1, 0xD800]));
    let parts = [open, Value::from_i32(-12), Value::NULL, wide, Value::TRUE];
    let text = arena.short_template(&parts).expect("short");
    assert_eq!(
        arena.code_units(text),
        "<-12null\u{3B1}"
            .encode_utf16()
            .chain([0xD800])
            .chain("true".encode_utf16())
            .collect::<Vec<u16>>()
    );
    assert_eq!(arena.short_template(&[]), Some(StringId::EMPTY));
    let long = arena.intern_latin1(&[b'x'; SHORT_TEMPLATE + 1]);
    assert_eq!(arena.short_template(&[Value::from_string(long)]), None);
    let half = Value::from_string(arena.intern_latin1(&[b'x'; SHORT_TEMPLATE / 2]));
    let whole = arena.short_template(&[half, half]).expect("at the limit");
    assert_eq!(arena.len(whole) as usize, SHORT_TEMPLATE);
    assert_eq!(arena.short_template(&[half, open, half]), None);
}

#[test]
fn templates_past_the_inline_buffer_still_copy_short_text() {
    let mut arena = StringArena::new();
    let head = Value::from_string(arena.intern_latin1(b"<li class=\""));
    let name = Value::from_string(arena.intern_latin1(b"product-1"));
    let tail = Value::from_string(arena.intern_latin1(b"\">7</li>"));
    let parts = [head, name, Value::from_i32(7), tail];
    let id = arena.short_template(&parts).expect("template");
    assert_eq!(
        arena.to_rust_string_lossy(id),
        "<li class=\"product-17\">7</li>"
    );
    assert!(arena.is_ascii(id));
    let fill = arena.intern_latin1(&[b'x'; TEMPLATE_INLINE]);
    let wide = arena
        .short_template(&[Value::from_string(fill), Value::from_string(fill)])
        .expect("past the inline buffer");
    assert_eq!(arena.len(wide) as usize, TEMPLATE_INLINE * 2);
    let full = arena.intern_latin1(&[b'x'; SHORT_TEMPLATE]);
    assert_eq!(
        arena.short_template(&[Value::from_string(full), head]),
        None
    );
}

#[test]
fn single_ascii_characters_are_never_allocated() {
    let mut arena = StringArena::new();
    let text = arena.intern_latin1(b"ab\xE9");
    let wide = arena.intern_utf16(&[0x61, 0x3B1]);
    let inner = arena.slice(text, 1, 2);
    let count = arena.iter_dynamic().count();
    let (a, b) = (StringId(1 + 97), StringId(1 + 98));
    assert_eq!(arena.slice(text, 0, 1), a);
    assert_eq!(arena.slice(inner, 0, 1), b);
    assert_eq!(arena.slice(wide, 0, 1), a);
    assert_eq!(arena.unit_text(98), b);
    assert_eq!(arena.ascii_char(inner, 0), Some(b));
    assert_eq!(arena.ascii_char(inner, 1), None);
    assert_eq!(arena.ascii_char(text, 3), None);
    assert_eq!(arena.ascii_char(a, 0), Some(a));
    assert_eq!(arena.iter_dynamic().count(), count);
}

#[test]
fn appended_text_reads_the_same_as_it_grows() {
    let source = "const pieces = ['a', 7, -1.5, 'é', '€', '😀', true, null, undefined, '',
        'x'.repeat(30)];
        const join = (parts) => { let s = ''; for (const p of parts) s += p; return s };
        const units = (s) => { const out = [];
            for (let i = 0; i < s.length; i++) out.push(s.charCodeAt(i)); return out.join() };
        const good = [];
        for (const a of pieces) for (const b of pieces) {
            const c = pieces[good.length % 11], text = join([a, b, c]), other = `${a}${b}${c}`,
                joined = [String(a), String(b), String(c)].join('');
            const key = {}; key[text] = 1;
            good.push(text === other && text === joined && key[joined] === 1
                && new Map([[text, 1]]).get(other) === 1 && units(text) === units(joined)
                && text.length === joined.length && ''.concat(a, b, c) === text);
        }
        good.length === 121 && good.every(Boolean)";
    assert_eq!(crate::eval_fresh(source).as_deref(), Ok("true"));
}

#[test]
fn reading_the_end_of_growing_text_does_not_put_it_together() {
    let mut arena = StringArena::new();
    let mut text = arena.intern_latin1(&[b'x'; 300]);
    for unit in [0x61, 0xE9, 0x20AC] {
        let added = arena.unit_text(unit);
        text = arena.rope(text, added);
        let last = arena.len(text) - 1;
        assert_eq!(arena.unit_at(text, last), Some(unit));
        let single = arena.slice(text, last, 1);
        assert_eq!(arena.code_units(single), [unit]);
        assert!(matches!(arena.pending_of(text), Pending::Rope(..)));
    }
    let source = "let s = 'x'.repeat(300), good = true;
        for (const c of ['a', 'é', '€', '😀']) {
            s += c; const at = s.length - c.length;
            good &&= s.charCodeAt(at) === c.charCodeAt(0) && s.charAt(at) === c[0]
                && s.at(-c.length) === c[0] && s.codePointAt(at) === c.codePointAt(0) && s[at] === c[0];
        }
        good && isNaN(s.charCodeAt(s.length)) && s.charAt(s.length) === '' && s.at(s.length) === undefined";
    assert_eq!(crate::eval_fresh(source).as_deref(), Ok("true"));
}

#[test]
fn plus_and_templates_leave_objects_to_the_full_algorithm() {
    let source = "const log = [], make = (name, value) => ({ valueOf() { log.push(name + '.v');
                for (let i = 0; i < 9; i++) log.concat([{ i }]); return value + '' },
                toString() { log.push(name + '.s'); return value + value } });
        const a = make('a', 'x'), b = make('b', 'y'); let errors = 0;
        for (const run of [() => 'a' + Symbol(), () => Symbol() + 'a', () => `${Symbol()}`,
            () => ''.concat(Symbol())])
            try { run() } catch (e) { errors += e instanceof TypeError }
        [a + b, 'p' + a, a + 'q', a + 1, `${a}-${b}`, 'n' + 12n, 3n + 'n', 'd' + new Date(NaN),
            [1, 2] + 'l', ''.concat(a, 'mid', b), errors, log.join()].join('|')";
    assert_eq!(
        crate::eval_fresh(source).as_deref(),
        Ok("xy|px|xq|x1|xx-yy|n12|3n|dInvalid Date|1,2l|xxmidyy|4|\
             a.v,b.v,a.v,a.v,a.v,a.s,b.s,a.s,b.s")
    );
}

#[test]
fn latin1_text_becomes_utf8_source() {
    let mut arena = StringArena::new();
    for id in samples(&mut arena) {
        let units = arena.code_units(id);
        let expected = units.iter().all(|&unit| unit < 0x100);
        let text = arena.latin1_to_utf8(id);
        assert_eq!(text.is_some(), expected && !arena.is_utf16(id));
        if let Some(text) = text {
            assert_eq!(text.encode_utf16().collect::<Vec<_>>(), units);
        }
    }
    let long: Vec<u8> = (0..=255).cycle().take(1000).collect();
    let id = arena.intern_latin1(&long);
    let text = arena.latin1_to_utf8(id).expect("latin1");
    assert!(
        text.chars()
            .map(u32::from)
            .eq(long.iter().copied().map(u32::from))
    );
}

#[test]
fn tiny_templates_match_general_path_around_short_boundary() {
    let mut arena = StringArena::new();
    let open = Value::from_string(arena.intern_latin1(b"<"));
    assert_eq!(arena.short_template(&[]), Some(StringId::EMPTY));
    let x = Value::from_string(arena.intern_latin1(b"x"));
    let before = arena.iter_dynamic().count();
    let single = arena
        .short_template(&[Value::from_string(StringId::EMPTY), x])
        .expect("single");
    assert_eq!(single, StringId(1 + u32::from(b'x')));
    assert_eq!(arena.iter_dynamic().count(), before);
    let close = Value::from_string(arena.intern_latin1(b"12>"));
    let exact_parts = [open, Value::from_i32(1234567890), close];
    let exact = arena.short_template(&exact_parts).expect("exact");
    assert_eq!(arena.len(exact), 14);
    assert!(arena.is_ascii(exact));
    assert_eq!(arena.ascii_bytes(exact), Some(&b"<123456789012>"[..]));
    let overflow_close = Value::from_string(arena.intern_latin1(b"123>"));
    let overflow_parts = [open, Value::from_i32(1234567890), overflow_close];
    let overflow = arena.short_template(&overflow_parts).expect("overflow");
    assert_eq!(arena.to_rust_string_lossy(overflow), "<1234567890123>");
    assert_eq!(arena.len(overflow), 15);
    let min_close = Value::from_string(arena.intern_latin1(b">"));
    let min_id = arena
        .short_template(&[open, Value::from_i32(i32::MIN), min_close])
        .expect("i32::MIN tiny");
    assert!(arena.is_ascii(min_id));
    assert_eq!(arena.ascii_bytes(min_id), Some(&b"<-2147483648>"[..]));
    let ascii = arena.intern_latin1(b"slice text");
    let slice = arena.slice(ascii, 0, 5);
    let rope = arena.rope(slice, ascii);
    let latin1 = arena.intern_latin1(b"\xE9");
    let utf16 = arena.intern_utf16(&[0x3B1]);
    let parts = [
        Value::from_i32(i32::MIN),
        Value::from_i32(i32::MAX),
        Value::from_i32(0),
        Value::from_f64(-0.0),
        Value::from_f64(1.5),
        Value::TRUE,
        Value::FALSE,
        Value::NULL,
        Value::UNDEFINED,
        Value::from_string(latin1),
        Value::from_string(utf16),
        Value::from_string(slice),
        Value::from_string(rope),
    ];
    for part in parts {
        let items = [open, part, close];
        let got = arena.short_template(&items).expect("short template");
        let mut out = TextBuilder::default();
        for &item in &items {
            assert!(out.push_primitive(&arena, item));
        }
        let expected_id = out.finish(&mut arena);
        let expected = arena.code_units(expected_id);
        assert_eq!(arena.code_units(got), expected);
    }
}

#[test]
fn tail_buffer_preserves_immutability_traits_slicing_and_gc() {
    let mut arena = StringArena::new();
    let mut s = arena.intern_str("0123456789ab");
    s = arena.concat(s, StringId(1 + u32::from(b'c'))).expect("c");
    assert_eq!(arena.len(s), 13);
    assert!(arena.buffers.is_empty());
    s = arena.concat(s, StringId(1 + u32::from(b'd'))).expect("d");
    assert_eq!(arena.len(s), 14);
    assert!(arena.buffers.is_empty());
    s = arena.concat(s, StringId(1 + u32::from(b'e'))).expect("e");
    assert_eq!(arena.len(s), 15);
    assert!(!arena.buffers.is_empty());
    let mut mid = StringId::EMPTY;
    for _ in 0..200 {
        s = arena.concat(s, StringId(1 + u32::from(b'x'))).expect("x");
        if arena.len(s) == 100 {
            mid = s;
        }
    }
    assert_eq!(arena.len(s), 215);
    assert_ne!(mid, StringId::EMPTY);
    let forked = arena
        .concat(mid, StringId(1 + u32::from(b'Z')))
        .expect("fork");
    assert_eq!(arena.len(mid), 100);
    assert_eq!(arena.code_units(mid).last(), Some(&u16::from(b'x')));
    assert_eq!(arena.len(forked), 101);
    assert_eq!(arena.code_units(forked).last(), Some(&u16::from(b'Z')));
    assert_eq!(arena.len(s), 215);
    assert_eq!(arena.code_units(s).last(), Some(&u16::from(b'x')));
    let latin = arena.intern_latin1(&[0xE9]);
    let s_latin = arena.concat(s, latin).expect("latin");
    assert!(arena.is_ascii(s));
    assert!(!arena.is_ascii(s_latin));
    assert_eq!(arena.code_units(s_latin).last(), Some(&0xE9));
    assert_eq!(arena.code_units(s).last(), Some(&u16::from(b'x')));
    let wide = arena.intern_utf16(&[0x20AC]);
    let s_wide = arena.concat(s_latin, wide).expect("wide");
    assert!(arena.is_utf16(s_wide));
    assert_eq!(arena.code_units(s_wide).last(), Some(&0x20AC));
    let mut short = arena.intern_str("0123456789ab");
    for &byte in b"cde" {
        short = arena
            .concat(short, StringId(1 + u32::from(byte)))
            .expect("short");
    }
    assert_eq!(arena.len(short), 15);
    let doubled = arena.concat(short, short).expect("double");
    assert_eq!(
        arena.to_rust_string_lossy(doubled),
        "0123456789abcde0123456789abcde"
    );
    let small = arena.slice(s, 5, 4);
    assert_eq!(arena.to_rust_string_lossy(small), "5678");
    arena.dynamic.begin_collection(true, |_, _| {});
    arena.settle(small);
    arena.sweep(true, drop);
    assert!(arena.buffers.is_empty());
    assert_eq!(arena.to_rust_string_lossy(small), "5678");
    let mut fresh = StringArena::new();
    let mut grown = fresh.intern_str("0123456789ab");
    for &byte in b"cde" {
        grown = fresh
            .concat(grown, StringId(1 + u32::from(byte)))
            .expect("grow");
    }
    for _ in 0..85 {
        grown = fresh
            .concat(grown, StringId(1 + u32::from(b'x')))
            .expect("x");
    }
    assert_eq!(fresh.len(grown), 100);
    let mut cloned = fresh.clone();
    cloned.dynamic.begin_collection(true, |_, _| {});
    cloned.sweep(true, drop);
    assert!(cloned.buffers.is_empty());
    assert_eq!(cloned.live_bytes(), 0);
}

#[test]
fn from_char_code_f64_and_static_char_access_match_v8() {
    let source = r#"(() => {
        const show = (value) => {
            const text = String.fromCharCode(value);
            const code = text.charCodeAt(0);
            return code >= 32 && code < 127 ? text : code;
        };
        const fromF64 = [97.9, NaN, Infinity, -Infinity, -0.0, 65536 + 65, 200.7,
            0x20AC + 0.5, { valueOf() { return 66 } }].map(show);
        const empties = [
            Number.isNaN("".charCodeAt(0)), "", "=".charCodeAt(0),
            Number.isNaN("=".charCodeAt(1)), Number.isNaN("=".charCodeAt(-1)),
            "=".charAt(0), "=".charAt(1), "=".charAt(-1), "abc".charCodeAt(),
        ];
        return JSON.stringify({ fromF64, empties });
    })()"#;
    let expected = concat!(
        r#"{"fromF64":["a",0,0,0,0,"A",200,8364,"B"],"#,
        r#""empties":[true,"",61,true,true,"=","","",97]}"#
    );
    assert_eq!(crate::eval_fresh(source).as_deref(), Ok(expected));
}

#[test]
fn tail_buffer_slots_are_reused_after_half_are_collected() {
    fn built(arena: &mut StringArena, index: u32) -> StringId {
        let mut text = arena.intern_str("0123456789ab");
        for &byte in b"cde" {
            text = arena
                .concat(text, StringId(1 + u32::from(byte)))
                .expect("prefix");
        }
        for digit in [1000, 100, 10, 1] {
            let byte = b'0' + ((index / digit) % 10) as u8;
            text = arena
                .concat(text, StringId(1 + u32::from(byte)))
                .expect("digit");
        }
        text
    }
    fn keep(arena: &mut StringArena, mut id: StringId) {
        while let Some(data) = arena.settle(id) {
            match data.children()[0] {
                Some(child) => id = child,
                None => return,
            }
        }
    }
    let mut arena = StringArena::new();
    let mut old = Vec::with_capacity(5000);
    for index in 0..5000 {
        old.push((built(&mut arena, index), index));
    }
    assert_eq!(arena.buffers.len(), 5000);
    let kept: Vec<_> = old
        .iter()
        .copied()
        .filter(|&(_, index)| index % 2 == 0)
        .collect();
    arena.dynamic.begin_collection(true, |_, _| {});
    for &(id, _) in &kept {
        keep(&mut arena, id);
    }
    arena.sweep(true, drop);
    let mut fresh = Vec::with_capacity(5000);
    for index in 5000..10000 {
        fresh.push((built(&mut arena, index), index));
    }
    let alive = kept.len() + fresh.len();
    assert!(arena.buffers.len() <= alive);
    assert!(arena.buffers.len() <= 5000 + alive);
    for &(id, index) in &kept {
        assert_eq!(
            arena.to_rust_string_lossy(id),
            format!("0123456789abcde{index:04}")
        );
    }
    for &(id, index) in &fresh {
        assert_eq!(
            arena.to_rust_string_lossy(id),
            format!("0123456789abcde{index:04}")
        );
    }
}

#[test]
fn chunked_text_builder_boundary_and_rope_shape() {
    let mut arena = StringArena::new();
    let mut flat = TextBuilder::default();
    flat.push_latin1(&vec![b'a'; CHUNK_BYTES - 1]);
    flat.push_byte(b'z');
    assert_eq!(flat.len(), CHUNK_BYTES);
    let flat_id = flat.finish(&mut arena);
    assert!(is_flat(&arena, flat_id));
    assert_eq!(arena.len(flat_id), CHUNK_BYTES as u32);
    let mut expected = vec![b'a'; CHUNK_BYTES - 1];
    expected.push(b'z');
    assert_eq!(
        arena.latin1_bytes(flat_id).as_deref(),
        Some(expected.as_slice())
    );

    let mut one_more = TextBuilder::default();
    one_more.push_latin1(&vec![b'a'; CHUNK_BYTES - 1]);
    one_more.push_byte(b'z');
    one_more.push_byte(b'!');
    let one_more_id = one_more.finish(&mut arena);
    assert!(!is_flat(&arena, one_more_id));
    assert!(arena.is_ascii(one_more_id));
    assert_eq!(arena.len(one_more_id), (CHUNK_BYTES + 1) as u32);
    expected.push(b'!');
    assert_eq!(
        arena.latin1_bytes(one_more_id).as_deref(),
        Some(expected.as_slice())
    );

    let total = CHUNK_BYTES * 2 + 100;
    let big = vec![b'k'; 600 * 1024];
    let build = || {
        let mut out = TextBuilder::default();
        out.push_latin1(&big);
        let mut special = [b'p'; 13];
        special[12] = 0xE9;
        out.push_latin1(&special);
        let mut added = big.len() + special.len();
        while added + 13 <= total {
            out.push_latin1(&[b'q'; 13]);
            added += 13;
        }
        if added < total {
            out.push_latin1(&vec![b'r'; total - added]);
        }
        out
    };
    let mut expected = Vec::with_capacity(total);
    expected.extend_from_slice(&big);
    let mut special = [b'p'; 13];
    special[12] = 0xE9;
    expected.extend_from_slice(&special);
    while expected.len() + 13 <= total {
        expected.extend_from_slice(&[b'q'; 13]);
    }
    if expected.len() < total {
        let tail = vec![b'r'; total - expected.len()];
        expected.extend_from_slice(&tail);
    }
    let multi = build();
    assert_eq!(multi.len(), total);
    let multi_id = multi.finish(&mut arena);
    assert!(!is_flat(&arena, multi_id));
    assert!(!arena.is_ascii(multi_id));
    assert!(!arena.is_utf16(multi_id));
    assert_eq!(
        arena.latin1_bytes(multi_id).as_deref(),
        Some(expected.as_slice())
    );
}

#[test]
fn with_capacity_above_chunk_bytes_stays_flat_until_exceeded() {
    let mut arena = StringArena::new();
    let mut flat = TextBuilder::with_capacity(CHUNK_BYTES + 1024);
    let bytes = vec![b'x'; CHUNK_BYTES + 1000];
    flat.push_latin1(&bytes);
    let flat_id = flat.finish(&mut arena);
    assert!(is_flat(&arena, flat_id));
    assert_eq!(arena.len(flat_id), bytes.len() as u32);
    assert_eq!(
        arena.latin1_bytes(flat_id).as_deref(),
        Some(bytes.as_slice())
    );

    let mut overflow = TextBuilder::with_capacity(CHUNK_BYTES + 1024);
    let bytes = (0..CHUNK_BYTES + 2048)
        .map(|i| if i % 2 == 0 { b'a' } else { b'b' })
        .collect::<Vec<u8>>();
    overflow.push_latin1(&bytes);
    let overflow_id = overflow.finish(&mut arena);
    assert!(!is_flat(&arena, overflow_id));
    assert_eq!(
        arena.latin1_bytes(overflow_id).as_deref(),
        Some(bytes.as_slice())
    );
}

#[test]
fn chunked_text_builder_truncate_as_text_and_widen() {
    let mut arena = StringArena::new();
    let pattern = (0..CHUNK_BYTES * 2 + 17)
        .map(|i| b'a' + (i % 26) as u8)
        .collect::<Vec<u8>>();
    let mut out = TextBuilder::default();
    out.push_latin1(&pattern);
    out.truncate(CHUNK_BYTES * 2 + 5);
    assert_eq!(out.len(), CHUNK_BYTES * 2 + 5);
    out.truncate(CHUNK_BYTES + 10);
    assert_eq!(out.len(), CHUNK_BYTES + 10);
    out.truncate(100);
    assert_eq!(out.len(), 100);
    let id = out.finish(&mut arena);
    assert!(is_flat(&arena, id));
    assert_eq!(arena.latin1_bytes(id).as_deref(), Some(&pattern[..100]));

    let mut zeroed = TextBuilder::default();
    zeroed.push_latin1(&vec![b'z'; CHUNK_BYTES + 5]);
    zeroed.truncate(0);
    assert_eq!(zeroed.len(), 0);
    assert_eq!(zeroed.finish(&mut arena), StringId::EMPTY);

    let mut flattened = TextBuilder::default();
    flattened.push_latin1(&vec![b'm'; CHUNK_BYTES + 20]);
    {
        let text = flattened.as_text();
        let Text::Latin1(slice) = text else {
            panic!("expected latin1");
        };
        assert_eq!(slice.len(), CHUNK_BYTES + 20);
        assert!(slice.iter().all(|&byte| byte == b'm'));
    }
    flattened.push_latin1(b"0123456789");
    assert_eq!(flattened.len(), CHUNK_BYTES + 30);
    let flattened_id = flattened.finish(&mut arena);
    let mut expected = vec![b'm'; CHUNK_BYTES + 20];
    expected.extend_from_slice(b"0123456789");
    assert_eq!(
        arena.latin1_bytes(flattened_id).as_deref(),
        Some(expected.as_slice())
    );

    let mut widened = TextBuilder::default();
    widened.push_latin1(&vec![b'a'; CHUNK_BYTES]);
    widened.push_latin1(&[0xE9; 10]);
    widened.push_text(Text::Utf16(&[0x20AC, 0xD83D]));
    widened.push_byte(b'!');
    widened.push_latin1(b"ok");
    assert_eq!(widened.len(), CHUNK_BYTES + 15);
    let widened_id = widened.finish(&mut arena);
    assert!(arena.is_utf16(widened_id));
    let mut expected = vec![u16::from(b'a'); CHUNK_BYTES];
    expected.extend([0xE9u16; 10]);
    expected.extend_from_slice(&[0x20AC, 0xD83D]);
    expected.push(u16::from(b'!'));
    expected.extend_from_slice(&[u16::from(b'o'), u16::from(b'k')]);
    assert_eq!(arena.code_units(widened_id), expected);
}

#[test]
fn chunked_text_builder_try_reserve_rejects_past_max() {
    let mut fresh = TextBuilder::default();
    assert!(fresh.try_reserve(1024));
    assert!(!fresh.try_reserve(MAX_STRING_UNITS as usize + 1));
    let mut chunked = TextBuilder::default();
    chunked.push_latin1(&vec![b'c'; CHUNK_BYTES + 10]);
    assert!(chunked.try_reserve(1024));
    assert!(!chunked.try_reserve(MAX_STRING_UNITS as usize));
}

#[test]
fn json_stringify_and_parse_round_trip_past_chunk_bytes() {
    let source = r#"
        (function () {
          var a = [];
          for (var i = 0; i < 60000; i++) a.push("item_" + i);
          var s = JSON.stringify(a);
          var p = JSON.parse(s);
          return [s.length > 524288, p.length, p[0], p[59999], s.slice(0, 10), s.slice(-13)].join("|");
        })()
    "#;
    assert_eq!(
        crate::eval_fresh(source).as_deref(),
        Ok("true|60000|item_0|item_59999|[\"item_0\",|\"item_59999\"]")
    );
}

#[test]
fn intern_ascii_and_text_builder_ascii_flag_preserve_representation() {
    let mut arena = StringArena::new();
    let inputs: [&[u8]; 5] = [
        b"",
        b"a",
        b"0123456789abcd",
        b"0123456789abcde",
        b"0123456789abcdef0123456789abcdef",
    ];
    for bytes in inputs {
        let id = arena.intern_ascii(bytes);
        assert_eq!(arena.to_rust_string_lossy(id).as_bytes(), bytes);
        assert!(arena.is_ascii(id));
        if bytes.len() >= 2 {
            assert!(
                arena
                    .get(id)
                    .is_some_and(|data| data.ascii_bytes().is_some())
            );
        }
    }
    let mut flat = TextBuilder::default();
    flat.push_ascii(b"0123456789abcdefghij");
    let flat_id = flat.finish(&mut arena);
    assert!(arena.is_ascii(flat_id));
    assert!(
        arena
            .get(flat_id)
            .is_some_and(|data| data.ascii_bytes().is_some())
    );
    let mut spilled = TextBuilder::default();
    spilled.push_ascii(&[b's'; 100]);
    let spilled_id = spilled.finish(&mut arena);
    assert!(arena.is_ascii(spilled_id));
    assert!(
        arena
            .get(spilled_id)
            .is_some_and(|data| data.ascii_bytes().is_some())
    );
    let mut chunked = TextBuilder::default();
    chunked.push_ascii(&vec![b'c'; 600_000]);
    let chunked_id = chunked.finish(&mut arena);
    assert!(arena.is_ascii(chunked_id));
    assert_eq!(arena.len(chunked_id), 600_000);
    let mut mixed = TextBuilder::default();
    mixed.push_ascii(b"hello");
    mixed.push_byte(0xE9);
    let mixed_id = mixed.finish(&mut arena);
    assert!(!arena.is_ascii(mixed_id));
    assert!(matches!(
        arena.get(mixed_id),
        Some(JsStringData::Latin1 { .. })
    ));
    assert_eq!(
        arena.latin1_bytes(mixed_id).as_deref(),
        Some(&b"hello\xe9"[..])
    );
}

#[test]
fn staging_text_builder_boundaries_ascii_and_latin1() {
    let mut arena = StringArena::new();
    for total in 0..=66 {
        let expected: Vec<u8> = (0..total).map(|i| b'a' + (i % 26) as u8).collect();
        for ascii in [false, true] {
            if ascii && total != 65 {
                continue;
            }
            let mut builder = TextBuilder::default();
            let mut start = 0usize;
            let mut step = 1usize;
            while start < total {
                let end = (start + step).min(total);
                if ascii {
                    builder.push_ascii(&expected[start..end]);
                } else {
                    builder.push_latin1(&expected[start..end]);
                }
                start = end;
                step = step % 9 + 1;
            }
            assert_eq!(builder.len(), total);
            let id = builder.finish(&mut arena);
            assert!(arena.is_ascii(id));
            match total {
                0 => assert_eq!(id, StringId::EMPTY),
                1 => assert_eq!(id, StringId(1 + u32::from(expected[0]))),
                29 => assert!(
                    arena
                        .get(id)
                        .is_some_and(|data| data.ascii_bytes().is_some())
                ),
                _ => {}
            }
            assert_eq!(arena.latin1_bytes(id).as_deref(), Some(expected.as_slice()));
        }
    }

    let staged_bytes: Vec<u8> = (0..29).map(|i| b'a' + (i % 26) as u8).collect();
    let mut staged = TextBuilder::default();
    staged.push_latin1(&staged_bytes);
    let text = staged.as_text();
    let Text::Latin1(slice) = text else {
        panic!("expected latin1");
    };
    assert_eq!(slice, staged_bytes.as_slice());

    for bytes in [&b"ab\xc3\xa9"[..], &b"0123456789\xc3\xa9"[..]] {
        let mut builder = TextBuilder::default();
        builder.push_latin1(bytes);
        let id = builder.finish(&mut arena);
        assert!(!arena.is_ascii(id));
        let expected: Vec<u16> = bytes.iter().map(|&byte| u16::from(byte)).collect();
        assert_eq!(arena.code_units(id), expected);
    }
    let mut block = [b'a'; 64];
    block[63] = 0xE9;
    let mut builder = TextBuilder::default();
    builder.push_latin1(&[b'a'; 64]);
    builder.push_latin1(&block);
    let id = builder.finish(&mut arena);
    assert!(!arena.is_ascii(id));
    let mut expected = vec![0x61u16; 128];
    expected[127] = 0xE9;
    assert_eq!(arena.code_units(id), expected);

    let mut builder = TextBuilder::default();
    builder.push_latin1(b"hello world 12345");
    builder.push_byte(0xE9);
    builder.truncate(17);
    let id = builder.finish(&mut arena);
    assert!(arena.is_ascii(id));
    assert_eq!(arena.to_rust_string_lossy(id), "hello world 12345");

    let mut builder = TextBuilder::default();
    builder.push_latin1(b"0123456789");
    builder.push_text(Text::Utf16(&[0x20AC]));
    builder.push_byte(b'!');
    builder.push_ascii(b"ok");
    let id = builder.finish(&mut arena);
    assert!(arena.is_utf16(id));
    let expected: Vec<u16> = b"0123456789"
        .iter()
        .map(|&byte| u16::from(byte))
        .chain([0x20AC, u16::from(b'!'), u16::from(b'o'), u16::from(b'k')])
        .collect();
    assert_eq!(arena.code_units(id), expected);

    let expected: Vec<u8> = (0..CHUNK_BYTES + 100)
        .map(|i| b'a' + (i % 26) as u8)
        .collect();
    let mut builder = TextBuilder::default();
    for chunk in expected.chunks(13) {
        builder.push_latin1(chunk);
    }
    let id = builder.finish(&mut arena);
    assert!(!is_flat(&arena, id));
    assert!(arena.is_ascii(id));
    assert_eq!(arena.latin1_bytes(id).as_deref(), Some(expected.as_slice()));
}

#[test]
fn join_add_fast_handles_medium_f64_and_shallow_ropes() {
    let mut arena = StringArena::new();
    let parent = arena.intern_latin1(b"xxSLICExx");
    let slice = arena.slice_view(parent, 2, 5);
    let latin = arena.adopt_latin1_chunk(vec![b'k'; 20], true);
    let left = arena.intern_latin1(b"left-");
    let right = arena.intern_latin1(b"right");
    let rope = arena.rope(left, right);
    let parts = [
        Value::from_string(slice),
        Value::from_string(latin),
        Value::from_string(rope),
        Value::from_f64(12.5),
        Value::from_f64(-0.0),
        Value::from_f64(f64::NAN),
        Value::from_i32(-42),
    ];
    let id = arena.join_add_fast(&parts).expect("medium join");
    let expected = format!("SLICE{}left-right12.50NaN-42", "k".repeat(20));
    assert_eq!(arena.to_rust_string_lossy(id), expected);
    assert_eq!(arena.scratch.len(), SHORT_TEMPLATE);

    let non_ascii = Value::from_string(arena.intern_latin1(b"\xc3\xa9"));
    let id = arena.join_add_fast(&[non_ascii]).expect("non-ascii");
    assert_eq!(arena.code_units(id), [0xC3, 0xA9]);
    assert_eq!(arena.scratch.len(), SHORT_TEMPLATE);

    let ab = arena.intern_latin1(b"ab");
    let cd = arena.intern_latin1(b"cd");
    let ef = arena.intern_latin1(b"ef");
    let inner = arena.rope(ab, cd);
    let deep = arena.rope(inner, ef);
    let id = arena
        .join_add_fast(&[Value::from_string(deep)])
        .expect("deep rope");
    assert_eq!(arena.to_rust_string_lossy(id), "abcdef");
    assert_eq!(arena.scratch.len(), SHORT_TEMPLATE);

    let x = Value::from_string(arena.intern_latin1(&[b'x'; 140]));
    let plus = Value::from_string(arena.intern_latin1(b"+"));
    let y = Value::from_string(arena.intern_latin1(&[b'y'; 140]));
    let id = arena.join_add_fast(&[x, plus, y]).expect("long join");
    let expected = format!("{}+{}", "x".repeat(140), "y".repeat(140));
    assert_eq!(arena.to_rust_string_lossy(id), expected);
    assert_eq!(arena.scratch.len(), SHORT_TEMPLATE);

    let source = r#"(function () {
        const prefix = "http://example.com/tag/";
        const slug = "long-tag-name-here";
        const url = prefix + slug;
        const pop = 12.5;
        const row = ' <a href="' + url + '" style="font-size: ' + pop
            + 'px; color: rgb(120, 0, 255)">' + slug + '</a> \n';
        const edge = "a:" + (-0) + ":" + NaN + ":" + Infinity + ":" + (-Infinity)
            + ":" + true + ":" + null + ":" + undefined;
        const nonAscii = "caf\u00e9" + "-" + pop + "-" + url;
        const over256 = "x".repeat(140) + "+" + "y".repeat(140);
        let calls = 0;
        const obj = { valueOf() { calls++; return "V"; } };
        const withObj = "p" + obj + "q";
        return [row.length, row, edge, nonAscii, over256.length, withObj, calls].join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).as_deref(),
        Ok(concat!(
            "128| <a href=\"http://example.com/tag/long-tag-name-here\" ",
            "style=\"font-size: 12.5px; color: rgb(120, 0, 255)\">",
            "long-tag-name-here</a> \n|",
            "a:0:NaN:Infinity:-Infinity:true:null:undefined|",
            "caf\u{e9}-12.5-http://example.com/tag/long-tag-name-here|",
            "281|pVq|1"
        ))
    );
}

#[test]
fn short_template_inline_boundary_and_js_conversion_order() {
    let mut arena = StringArena::new();
    let p63 = Value::from_string(arena.intern_latin1(&[b'a'; TEMPLATE_INLINE - 1]));
    let p62 = Value::from_string(arena.intern_latin1(&[b'a'; TEMPLATE_INLINE - 2]));
    for (pad, n, want) in [(p63, 9, 64), (p63, 10, 65), (p62, 99, 64), (p62, 100, 65)] {
        let id = arena.short_template(&[pad, Value::from_i32(n)]).expect("t");
        assert_eq!(arena.len(id), want);
    }
    let source = r#"(() => {
        const log = [], s = Symbol("s");
        const a = { toString() { log.push("a"); return "A"; } };
        const c = { toString() { log.push("c"); return "C"; } };
        let err = "";
        try { `${a}-${s}-${c}`; } catch (e) { err = e.name; }
        const ok = `${a}-${-0}-${1.5}-${NaN}-\u03b1-\u{1f600}-${"z".repeat(300)}`;
        return [err, log.join(","), ok.length, ok.slice(0, 17)].join("|");
    })()"#;
    let want = "TypeError|a,a|317|A-0-1.5-NaN-\u{3b1}-\u{1f600}-";
    assert_eq!(crate::eval_fresh(source).as_deref(), Ok(want));
}

#[test]
fn short_template_nursery_mixed_parts_and_evacuation() {
    fn keep_all(arena: &mut StringArena, id: StringId) {
        let children = arena.settle(id).map(JsStringData::children);
        if let Some(children) = children {
            for child in children.into_iter().flatten() {
                keep_all(arena, child);
            }
        }
    }
    fn template_len(arena: &mut StringArena, len: usize) -> Option<StringId> {
        if len == 0 {
            return arena.short_template(&[]);
        }
        let text: String = (0..len)
            .map(|index| char::from(b'a' + (index % 26) as u8))
            .collect();
        let part = Value::from_string(arena.intern_str(&text));
        arena.short_template(&[part])
    }
    let mut arena = StringArena::new();
    for len in [0usize, 1, 12, 13, 28, 64, 65, 256] {
        let id = template_len(&mut arena, len).expect("template");
        let expected: String = (0..len)
            .map(|index| char::from(b'a' + (index % 26) as u8))
            .collect();
        assert_eq!(arena.to_rust_string_lossy(id), expected, "len {len}");
        assert!(arena.is_ascii(id), "len {len}");
        assert_eq!(
            arena.ascii_bytes(id),
            Some(expected.as_bytes()),
            "len {len}"
        );
        if (13..=64).contains(&len) {
            assert!(
                matches!(
                    arena.get(id),
                    Some(JsStringData::Slice { parent, .. })
                        if *parent == crate::string::NURSERY_PARENT
                ),
                "len {len}"
            );
        }
    }
    assert_eq!(template_len(&mut arena, 257), None);
    let base = template_len(&mut arena, 28).expect("base");
    let base_text = arena.to_rust_string_lossy(base);
    let prefix = Value::from_string(arena.intern_str("pre"));
    let second = arena
        .short_template(&[Value::from_string(base), prefix])
        .expect("second template");
    assert_eq!(
        arena.to_rust_string_lossy(second),
        format!("{base_text}pre")
    );
    let sliced = arena.slice(base, 2, 10);
    assert_eq!(arena.to_rust_string_lossy(sliced), &base_text[2..12]);
    let view = arena.slice_view(base, 3, 8);
    assert_eq!(arena.to_rust_string_lossy(view), &base_text[3..11]);
    let rope = arena.rope(base, sliced);
    let rope_text = format!("{base_text}{}", &base_text[2..12]);
    assert_eq!(arena.to_rust_string_lossy(rope), rope_text);
    let prefix_id = prefix.as_string().expect("prefix");
    arena.remember_key(base, crate::atom::Atom(900));
    let survivors = [base, second, sliced, view, rope, prefix_id];
    arena.dynamic.begin_collection(false, |_, _| {});
    for &id in &survivors {
        keep_all(&mut arena, id);
    }
    arena.sweep(false, drop);
    assert!(matches!(arena.get(base), Some(JsStringData::Latin1 { .. })));
    assert!(matches!(
        arena.get(second),
        Some(JsStringData::Latin1 { .. })
    ));
    assert_eq!(arena.to_rust_string_lossy(base), base_text);
    assert!(arena.is_ascii(base));
    assert_eq!(arena.key_atom(base), Some(crate::atom::Atom(900)));
    assert_eq!(
        arena.to_rust_string_lossy(second),
        format!("{base_text}pre")
    );
    assert_eq!(arena.to_rust_string_lossy(sliced), &base_text[2..12]);
    assert_eq!(arena.to_rust_string_lossy(view), &base_text[3..11]);
    assert_eq!(arena.to_rust_string_lossy(rope), rope_text);
    let fresh = template_len(&mut arena, 28).expect("fresh");
    let fresh_text = arena.to_rust_string_lossy(fresh);
    let survivors = [base, second, sliced, view, rope, prefix_id, fresh];
    arena.dynamic.begin_collection(true, |_, _| {});
    for &id in &survivors {
        keep_all(&mut arena, id);
    }
    arena.sweep(true, drop);
    assert!(arena.nursery.is_none());
    assert_eq!(arena.to_rust_string_lossy(base), base_text);
    assert_eq!(arena.to_rust_string_lossy(fresh), fresh_text);
    assert_eq!(arena.to_rust_string_lossy(sliced), &base_text[2..12]);
    assert_eq!(arena.to_rust_string_lossy(rope), rope_text);
    let mut incremental = StringArena::new();
    let inc = template_len(&mut incremental, 28).expect("incremental");
    let inc_text = incremental.to_rust_string_lossy(inc);
    incremental.remember_key(inc, crate::atom::Atom(901));
    incremental.dynamic.begin_collection(true, |_, _| {});
    keep_all(&mut incremental, inc);
    incremental.begin_sweep(0, drop);
    let _ = incremental.sweep_some(usize::MAX);
    assert!(incremental.nursery.is_none());
    assert!(matches!(
        incremental.get(inc),
        Some(JsStringData::Latin1 { .. })
    ));
    assert_eq!(incremental.to_rust_string_lossy(inc), inc_text);
    assert!(incremental.is_ascii(inc));
    assert_eq!(incremental.key_atom(inc), Some(crate::atom::Atom(901)));
}

#[test]
fn nursery_rollover_and_hash_promotion_for_switch_and_keys() {
    let mut arena = StringArena::new();
    let pattern = arena.intern_latin1(b"ab");
    let mut ids = Vec::new();
    for _ in 0..600 {
        let id = arena
            .repeat_latin1_nursery(pattern, 32, true)
            .expect("nursery repeat");
        assert!(matches!(
            arena.get(id),
            Some(JsStringData::Slice { parent, .. })
                if *parent == crate::string::NURSERY_PARENT
        ));
        ids.push(id);
    }
    assert!(ids.iter().any(|&id| matches!(
        arena.get(id),
        Some(JsStringData::Slice { start, .. }) if *start >= (1 << 14)
    )));
    let expected = b"abababababababababababababababab";
    for &id in &ids {
        assert_eq!(arena.ascii_bytes(id), Some(&expected[..]));
    }
    arena.dynamic.begin_collection(false, |_, _| {});
    for &id in &ids {
        let _ = arena.settle(id);
    }
    arena.sweep(false, drop);
    for &id in &ids {
        assert!(matches!(arena.get(id), Some(JsStringData::Latin1 { .. })));
        assert_eq!(arena.ascii_bytes(id), Some(&expected[..]));
    }
    let c = StringId(1 + u32::from(b'c'));
    let hash_id = arena
        .repeat_latin1_nursery(c, 64, true)
        .expect("nursery 64");
    assert!(matches!(
        arena.get(hash_id),
        Some(JsStringData::Slice { parent, .. })
            if *parent == crate::string::NURSERY_PARENT
    ));
    let hash = arena.hash_of(hash_id);
    assert_ne!(arena.known_hash(hash_id), 0);
    assert_eq!(arena.known_hash(hash_id), hash);
    let text = "c".repeat(64);
    let other = arena.intern_str(&text);
    assert_eq!(hash, arena.hash_of(other));
    assert!(matches!(
        arena.get(hash_id),
        Some(JsStringData::Latin1 { .. })
    ));
    let source = r#"(() => {
        const k64 = "c".repeat(64);
        const t = `prefix-${"x".repeat(20)}`;
        let sw = "no";
        switch (k64) { case "c".repeat(64): sw = "yes"; break; }
        const map = new Map([[k64, 7], [t, 9]]);
        const obj = { [k64]: 11, [t]: 13 };
        return [
            sw,
            map.get("c".repeat(64)),
            map.get("prefix-" + "x".repeat(20)),
            obj["c".repeat(64)],
            obj["prefix-" + "x".repeat(20)],
            k64 === "c".repeat(64),
            k64 == "c".repeat(64),
            "a".repeat(64) < k64,
            k64.charAt(63),
            k64.charCodeAt(63),
            k64.slice(1, 4),
            /x{20}/.exec(t)[0].length,
        ].join("|");
    })()"#;
    let want = "yes|7|9|11|13|true|true|true|c|99|ccc|20";
    assert_eq!(crate::eval_fresh(source).as_deref(), Ok(want));
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"var k64 = "c".repeat(64);
        var t = `prefix-${"x".repeat(20)}`;
        var map = new Map([[k64, 7], [t, 9]]);
        var obj = { [k64]: 11, [t]: 13 };
        function checks() {
            let sw = "no";
            switch (k64) { case "c".repeat(64): sw = "yes"; break; }
            return [sw, map.get("c".repeat(64)), map.get("prefix-" + "x".repeat(20)),
                obj["c".repeat(64)], obj["prefix-" + "x".repeat(20)],
                k64 === "c".repeat(64), k64 == "c".repeat(64),
                "a".repeat(64) < k64, k64.charAt(63), k64.charCodeAt(63),
                k64.slice(1, 4), /x{20}/.exec(t)[0].length].join("|");
        }"#;
    engine.eval_script(setup).expect("setup");
    assert_eq!(engine.eval_script("checks()").expect("before"), want);
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(engine.eval_script("checks()").expect("after young"), want);
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(engine.eval_script("checks()").expect("after full"), want);
}

#[test]
fn fast_flat_slice_and_left_static_concat_preserve_semantics() {
    let mut arena = StringArena::new();
    let alpha = arena.intern_str("alpha");
    let cut = arena.slice(alpha, 1, 4);
    assert_eq!(arena.to_rust_string_lossy(cut), "lpha");
    assert!(matches!(
        arena.get(cut),
        Some(JsStringData::AsciiShort { .. })
    ));
    let head = StringId(1 + u32::from(b'A'));
    let joined = arena.concat(head, cut).expect("static left concat");
    assert_eq!(arena.to_rust_string_lossy(joined), "Alpha");
    let sentence =
        arena.intern_str("Contact ann@example.com or +1 (555) 010-9999 before 2024-03-15.");
    let word = arena.slice(sentence, 0, 7);
    assert_eq!(arena.to_rust_string_lossy(word), "Contact");
    assert!(matches!(
        arena.get(word),
        Some(JsStringData::Slice { parent, .. }) if *parent == sentence
    ));
    assert_eq!(arena.slice(sentence, 0, 63), sentence);
    let long = arena.intern_str(&"a".repeat(80));
    let short_from_long = arena.slice(long, 5, 6);
    assert_eq!(arena.to_rust_string_lossy(short_from_long), "aaaaaa");
    assert!(matches!(
        arena.get(short_from_long),
        Some(JsStringData::AsciiShort { .. })
    ));
    let source = r#"(() => {
        const cases = ["alpha", "\u00e9cole", "\u03b1\u03b2\u03b3", "\u{1F600}a", ""];
        return cases.map((w) => w.charAt(0).toUpperCase() + w.slice(1)).join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).as_deref(),
        Ok("Alpha|\u{c9}cole|\u{391}\u{3b2}\u{3b3}|\u{1F600}a|")
    );
}
