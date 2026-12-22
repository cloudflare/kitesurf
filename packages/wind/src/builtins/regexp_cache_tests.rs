// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

use crate::atom::AtomTable;
use crate::compiler::bytecode::ChunkArena;
use crate::compiler::compile_script;
use crate::parser::parse_script;

const DUMP_SCRIPTS: [&str; 9] = [
    "let r = /abc/g; r;",
    "let r = /a|b*/i; r.test('b');",
    "let r = /(?<n>a)\\k<n>/u; r;",
    "let r = /[\\uD800-\\uDBFF]+/; r;",
    "let r = /a\\/b/; let f = x => /a/.test(x); f('a');",
    "let r = /\\p{Letter}/u; r;",
    "function f() { return /x\\d+/gi; } f();",
    "let r = /[/]<!--/; r;",
    "let r = /a/u; r;",
];

fn atom_name(atoms: &AtomTable, atom: crate::atom::Atom) -> String {
    if atom.is_invalid() {
        return "<invalid>".to_owned();
    }
    atoms.resolve(atom).unwrap_or("<symbol>").to_owned()
}

fn dump_regex_scripts() -> String {
    let mut out = String::new();
    for (script_index, source) in DUMP_SCRIPTS.iter().enumerate() {
        let mut atoms = AtomTable::new();
        let mut heap = Heap::new();
        let program = parse_script(source, &mut atoms, false).expect("parse");
        let mut chunks = ChunkArena::new();
        let root =
            compile_script(&program, &mut heap, &mut atoms, &mut chunks, false).expect("compile");
        out.push_str(&format!("script {script_index} root={}\n", root.0.get()));
        for index in 1..=chunks.len() {
            let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
            let body = chunks
                .get(crate::value::ChunkId::new(raw))
                .and_then(|chunk| chunk.as_resident())
                .expect("resident");
            out.push_str(&format!(
                "chunk {index} name={} flags={:#x} params={} length={} max_regs={}\n",
                atom_name(&atoms, body.name),
                body.flags.0,
                body.param_count,
                body.length,
                body.max_regs
            ));
            out.push_str("code");
            for word in &body.code {
                out.push_str(&format!(" {word:08x}"));
            }
            out.push('\n');
            out.push_str("consts");
            for value in &body.consts {
                out.push_str(&format!(" {:016x}", value.to_bits()));
            }
            out.push('\n');
            out.push_str("atoms");
            for &atom in &body.atoms {
                out.push_str(&format!(" {}", atom_name(&atoms, atom)));
            }
            out.push('\n');
            out.push_str("ics");
            for ic in &body.ics {
                out.push_str(&format!(
                    " {}:{}:{:x}:{:x}",
                    atom_name(&atoms, ic.atom),
                    ic.shape.0,
                    ic.slot_or_pic,
                    ic.aux
                ));
            }
            out.push('\n');
            out.push_str("upvalues");
            for upvalue in &body.upvalues {
                out.push_str(&format!(
                    " {}:{}",
                    u8::from(upvalue.is_local),
                    upvalue.index
                ));
            }
            out.push('\n');
            out.push_str("handlers");
            for handler in &body.handlers {
                out.push_str(&format!(
                    " {}:{}:{}:{}:{}",
                    handler.try_start,
                    handler.try_end,
                    handler.handler_pc,
                    handler.catch_reg,
                    u8::from(handler.is_finally)
                ));
            }
            out.push('\n');
            out.push_str("children");
            for child in &body.child_chunks {
                out.push_str(&format!(" {}", child.0.get()));
            }
            out.push('\n');
            out.push_str("spans");
            for span in &body.spans {
                out.push_str(&format!(" {}:{}", span.start, span.end));
            }
            out.push_str(&format!(
                " src {}:{}\n",
                body.source_span.start, body.source_span.end
            ));
        }
    }
    out
}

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
        ("let r = /a/gg;", "Duplicate regular expression flag"),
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
    let mut cache = RegExpCache::new();
    assert!(cache.compile(&units("a"), flags(0)).is_ok());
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
fn regex_literal_compilation_is_bytecode_stable() {
    let expected = r#"script 0 root=1
chunk 1 name=script flags=0x0 params=0 length=0 max_regs=2
code 00001127 00000000 00011527 00010000 00010f27 00000000 0000011f 00000125
consts fffa000000000081 fffa000000000068 fffa000000000082
atoms r
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children
spans 0:0 0:0 8:14 8:14 0:15 0:15 16:17 16:18 src 0:4294967295
script 1 root=1
chunk 1 name=script flags=0x0 params=0 length=0 max_regs=4
code 00001127 00000000 00011527 00010000 00010f27 00000000 0000021f 00020301 06010123 00000125
consts fffa000000000081 fffa00000000006a fffa000000000063 fffa000000000082
atoms r
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0 test:0:0:0
upvalues
handlers
children
spans 0:0 0:0 8:15 8:15 0:16 0:16 17:18 24:27 17:28 17:29 src 0:4294967295
script 2 root=1
chunk 1 name=script flags=0x0 params=0 length=0 max_regs=2
code 00001127 00000000 00011527 00010000 00010f27 00000000 0000011f 00000125
consts fffa000000000081 fffa000000000076 fffa000000000082
atoms r
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children
spans 0:0 0:0 8:23 8:23 0:24 0:24 25:26 25:27 src 0:4294967295
script 3 root=1
chunk 1 name=script flags=0x0 params=0 length=0 max_regs=2
code 00001127 00000000 00011527 00010000 00010f27 00000000 0000011f 00000125
consts fffa000000000081 fffa000000000000 fffa000000000082
atoms r
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children
spans 0:0 0:0 8:26 8:26 0:27 0:27 28:29 28:30 src 0:4294967295
script 4 root=2
chunk 1 name=<invalid> flags=0x2 params=1 length=1 max_regs=5
code 00031527 00010000 00010400 06010223 00000225
consts fffa000000000062 fffa000000000000
atoms
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0 test:0:0:0
upvalues
handlers
children
spans 29:32 29:32 38:39 29:40 24:40 src 24:40
chunk 2 name=script flags=0x0 params=0 length=0 max_regs=4
code 00001127 00000000 00001127 00000001 00011527 00010000 00010f27 00000000 00011227 00000000 00020201 00011e27 00020201 00010f27 00000001 0001011f 00000203 00030301 00010122 00000125
consts fffa000000000081 fffa000000000000 fffa000000000067 fffa000000000062 fffa000000000082
atoms r f name
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children 1
spans 0:0 0:0 0:0 0:0 8:14 8:14 0:15 0:15 24:40 24:40 16:41 16:41 16:41 16:41 16:41 42:43 42:48 44:47 42:48 42:49 src 0:4294967295
script 5 root=1
chunk 1 name=script flags=0x0 params=0 length=0 max_regs=2
code 00001127 00000000 00011527 00010000 00010f27 00000000 0000011f 00000125
consts fffa000000000081 fffa000000000076 fffa000000000082
atoms r
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children
spans 0:0 0:0 8:21 8:21 0:22 0:22 23:24 23:25 src 0:4294967295
script 6 root=2
chunk 1 name=f flags=0x0 params=0 length=0 max_regs=2
code 00011527 00010000 00000125
consts fffa000000000081 fffa000000000082
atoms
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children
spans 22:30 22:30 15:31 src 0:33
chunk 2 name=script flags=0x0 params=0 length=0 max_regs=3
code 00001027 00000000 00011227 00000000 00010f27 00000000 0000011f 00000203 00000122 00000125
consts fffa000000000083
atoms f
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children 1
spans 0:0 0:0 0:0 0:0 0:0 0:0 34:35 34:37 34:37 34:38 src 0:4294967295
script 7 root=1
chunk 1 name=script flags=0x0 params=0 length=0 max_regs=2
code 00001127 00000000 00011527 00010000 00010f27 00000000 0000011f 00000125
consts fffa000000000081 fffa000000000000 fffa000000000082
atoms r
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children
spans 0:0 0:0 8:17 8:17 0:18 0:18 19:20 19:21 src 0:4294967295
script 8 root=1
chunk 1 name=script flags=0x0 params=0 length=0 max_regs=2
code 00001127 00000000 00011527 00010000 00010f27 00000000 0000011f 00000125
consts fffa000000000062 fffa000000000076 fffa000000000081
atoms r
ics iterator:0:0:0 next:0:0:0 done:0:0:0 value:0:0:0 return:0:0:0 defineProperty:0:0:0
upvalues
handlers
children
spans 0:0 0:0 8:12 8:12 0:13 0:13 14:15 14:16 src 0:4294967295
"#;
    assert_eq!(dump_regex_scripts(), expected);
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

fn exec_at(
    cache: &mut RegExpCache,
    heap: &mut Heap,
    pattern: &str,
    bits: u16,
    input: StringId,
    start: u32,
) -> Option<RegExpMatch> {
    let pattern = heap.strings.intern_str(pattern);
    cache
        .exec(heap, pattern, flags(bits), input, start)
        .expect("exec")
}

fn assert_escape(heap: &mut Heap, input: StringId, expected: &str) {
    let escaped = escape_regexp_pattern(heap, input);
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
    let mut cache = RegExpCache::new();
    let compiled = cache.compile(&units("a"), flags(RegExpFlags::UNICODE_SETS));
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
    let mut bad_cache = RegExpCache::new();
    let err = bad_cache
        .compile(&units("("), flags(0))
        .expect_err("bad group");
    assert_eq!(err.kind, ErrorKind::SyntaxError);
    assert!(bad_cache.is_empty());
    let mut heap = Heap::new();
    let mut cache = RegExpCache::new();
    let input = heap.strings.intern_str("2026-12");
    let pattern = r"(?<year>\d{4})-(?<month>\d{2})";
    let matched = exec_at(&mut cache, &mut heap, pattern, 0, input, 0).expect("match");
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
    let indexed = exec_at(
        &mut cache,
        &mut heap,
        "(a)(b)?",
        RegExpFlags::HAS_INDICES,
        input,
        0,
    )
    .expect("match");
    assert_eq!(indexed.range, 0..1);
    assert_eq!(indexed.captures, vec![Some(0..1), None]);
    let expected = [Some(0..1), Some(0..1), None];
    assert_eq!(indexed.indices.as_deref(), Some(&expected[..]));

    let sticky = RegExpFlags::STICKY;
    let input = heap.strings.intern_str("ab");
    assert!(exec_at(&mut cache, &mut heap, "b", sticky, input, 0).is_none());
    let at_one = exec_at(&mut cache, &mut heap, "b", sticky, input, 1).expect("match");
    assert_eq!(at_one.range, 1..2);
}

#[test]
fn latin1_fast_path_keeps_utf16_offsets() {
    let mut heap = Heap::new();
    let mut cache = RegExpCache::new();
    let latin = heap.strings.intern_str("café");
    let matched = exec_at(&mut cache, &mut heap, "é", 0, latin, 0).expect("match");
    assert_eq!(matched.range, 3..4);
    let ascii = heap.strings.intern_str("abc");
    let matched = exec_at(&mut cache, &mut heap, "b", 0, ascii, 0).expect("match");
    assert_eq!(matched.range, 1..2);
}

#[test]
fn utf16_and_str_paths_handle_non_bmp_and_lone_surrogates() {
    let mut heap = Heap::new();
    let mut cache = RegExpCache::new();
    let emoji_input = heap.strings.intern_str("a😀b");
    let unicode = RegExpFlags::UNICODE;
    let matched = exec_at(&mut cache, &mut heap, "😀", unicode, emoji_input, 0);
    assert_eq!(match_range(matched), 1..3);
    let matched = exec_at(&mut cache, &mut heap, "b", 0, emoji_input, 0);
    assert_eq!(match_range(matched), 3..4);

    let lone = heap.strings.intern_utf16(&[0x0061, 0xD800, 0x0062]);
    let matched = exec_at(&mut cache, &mut heap, "a.b", 0, lone, 0);
    assert_eq!(match_range(matched), 0..3);

    let greek = heap.strings.intern_str("αβγ");
    assert!(heap.strings.is_utf16(greek));
    let matched = exec_at(&mut cache, &mut heap, "β", 0, greek, 0);
    assert_eq!(match_range(matched), 1..2);

    let compiled = cache.compile(&units("b"), flags(0)).expect("compile");
    assert_eq!(compiled.exec_str("a😀b", 0).expect("match").range, 3..4);
    assert!(compiled.exec_str("a😀b", 2).is_none());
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
        let source = escape_regexp_source(&mut heap, input);
        assert_eq!(heap_text(&heap, source), expected);
    }
}
