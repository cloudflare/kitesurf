// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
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
        arena.get(min).map(|data| &data.kind),
        Some(StringKind::Ascii(_))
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
        arena.get(date).map(|data| &data.kind),
        Some(StringKind::Ascii(_))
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
    let mut text = arena.intern_latin1(b"0123456789abcdef");
    while arena.len(text) < MAX_STRING_UNITS {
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
    assert!(matches!(
        arena.get(exact).map(|data| &data.kind),
        Some(StringKind::Ascii(text)) if text.as_bytes() == b"<123456789012>"
    ));
    let overflow_close = Value::from_string(arena.intern_latin1(b"123>"));
    let overflow_parts = [open, Value::from_i32(1234567890), overflow_close];
    let overflow = arena.short_template(&overflow_parts).expect("overflow");
    assert_eq!(arena.to_rust_string_lossy(overflow), "<1234567890123>");
    assert_eq!(arena.len(overflow), 15);
    let min_close = Value::from_string(arena.intern_latin1(b">"));
    let min_id = arena
        .short_template(&[open, Value::from_i32(i32::MIN), min_close])
        .expect("i32::MIN tiny");
    assert!(matches!(
        arena.get(min_id).map(|data| &data.kind),
        Some(StringKind::Ascii(text)) if text.as_bytes() == b"<-2147483648>"
    ));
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
