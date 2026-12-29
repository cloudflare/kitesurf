// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::ops::Range;
use alloc::{format, vec};
use alloc::vec::Vec;

use crate::builtins::regexp_cache::{CompiledRegExp, RegExpMatch, Steps};
use crate::heap::Heap;
use crate::parser::RegExpFlags as Flags;
use crate::string::TextView;

use super::check;

const PATTERNS: &[(&str, u16)] = &[
    (r#"(^|[^\\])"\\\/Qngr\((-?[0-9]+)\)\\\/""#, 0),
    (r#"(^|[^\\:])\/\/.*"#, 0),
    (r#"(^|[^\\])\/\*[\s\S]*?(?:\*\/|$)"#, 0),
    (r#"(^a|ab)"#, 0),
    (r#"(?:$|)ab|cd"#, 0),
    (r#"(?:$|a?)b"#, 0),
    (r#"%\w?$"#, 0),
    ("a$\nb", Flags::MULTILINE),
    ("TNQP=([^;]*)", Flags::IGNORE_CASE),
    ("TNQP=([^;]*)", Flags::IGNORE_CASE | Flags::UNICODE),
    ("sk", Flags::IGNORE_CASE),
    ("sk", Flags::IGNORE_CASE | Flags::UNICODE),
    ("skx", Flags::IGNORE_CASE),
    ("skx", Flags::IGNORE_CASE | Flags::UNICODE),
    ("[k]x", Flags::IGNORE_CASE),
    ("[k]x", Flags::IGNORE_CASE | Flags::UNICODE),
    ("[s]x", Flags::IGNORE_CASE),
    ("[s]x", Flags::IGNORE_CASE | Flags::UNICODE),
    (
        r#"[a-z][A-Z]|[A-Z]{2}[a-z]|[0-9][a-zA-Z]|[a-zA-Z][0-9]|[^a-zA-Z0-9 ]"#,
        0,
    ),
    (
        r#"TAXI|RUNUP|TAKEOFF|CLIMB|PATTERN|LEFT|RIGHT"#,
        Flags::IGNORE_CASE,
    ),
    (r#"\s?;\s?"#, 0),
    (r#""[^"\\\n\r]*"|true|false|null|-?\d+"#, 0),
    ("a|bc|def|ghij", 0),
    (r"\u00a0", 0),
    (r"[\u03c0\u2030]", 0),
    ("a.b", Flags::UNICODE),
    (".b", Flags::UNICODE),
    (r"\u{1f600}b", Flags::UNICODE),
    (r"a\u{1f600}b", Flags::UNICODE),
    (r"[a-z][A-Z]|[^a-zA-Z]", Flags::UNICODE),
    ("(?<=foo)bar", 0),
    (r"(?<!\\)\/\/", 0),
    (r"\bcat\b", 0),
    ("^foo", Flags::MULTILINE),
    (r"(?:^|:|,)(?:\s*\[)+", 0),
    ("a?b", 0),
    ("a*", 0),
    ("(?:)", 0),
    (r#"(^|[^\\:])\/\/.*"#, Flags::STICKY),
];

fn has(flags: Flags, bits: u16) -> bool {
    flags.0 & bits != 0
}

fn find(
    plain: &regress::Regex,
    flags: Flags,
    units: &[u16],
    start: usize,
) -> Option<regress::Match> {
    if has(flags, Flags::UNICODE | Flags::UNICODE_SETS) {
        return plain.find_from_utf16(units, start).next();
    }
    plain.find_from_ucs2(units, start).next()
}

fn whole_pair(units: &[u16], start: usize, flags: Flags) -> usize {
    let splits = has(flags, Flags::UNICODE | Flags::UNICODE_SETS)
        && start > 0
        && start < units.len()
        && char::decode_utf16(units[start - 1..=start].iter().copied()).count() == 1;
    start - usize::from(splits)
}

type Spans = (Range<u32>, Vec<Option<Range<u32>>>);

fn reference(
    compiled: &CompiledRegExp,
    plain: &regress::Regex,
    units: &[u16],
    start: usize,
) -> Option<Spans> {
    let start = whole_pair(units, start, compiled.flags());
    let found = find(plain, compiled.flags(), units, start)?;
    if compiled.is_sticky() && found.range.start != start {
        return None;
    }
    let narrow = |range: Range<usize>| range.start as u32..range.end as u32;
    let captures = found.captures.into_iter();
    Some((
        narrow(found.range),
        captures.map(|capture| capture.map(narrow)).collect(),
    ))
}

fn spans(matched: RegExpMatch) -> Spans {
    if let Some(indices) = &matched.indices {
        assert_eq!(indices[0], Some(matched.range.clone()));
        assert_eq!(indices[1..], matched.captures);
    }
    (matched.range, matched.captures)
}

fn compare(heap: &mut Heap, pattern: &str, bits: u16, subjects: &[Vec<u16>]) {
    let pattern_units: Vec<u16> = pattern.encode_utf16().collect();
    let compiled = CompiledRegExp::compile_with(&pattern_units, Flags(bits), Vec::new())
        .unwrap_or_else(|_| panic!("/{pattern}/ {bits:#x}"));
    let plain = compiled.regex.clone().without_hints();
    for subject in subjects {
        let id = heap.strings.intern_utf16(subject);
        for start in 0..=subject.len() {
            let expected = reference(&compiled, &plain, subject, start);
            let context = format!("/{pattern}/ {bits:#x} on {subject:x?} from {start}");
            let actual = compiled.exec_heap(heap, id, start as u32).map(spans);
            assert_eq!(actual, expected, "heap: {context}");
            let mut steps = Steps::new(u64::MAX);
            let view = TextView::Wide(subject);
            let actual = compiled.exec_view(view, start as u32, &mut steps);
            assert_eq!(actual.map(spans), expected, "view: {context}");
        }
    }
}

fn subjects() -> Vec<Vec<u16>> {
    let units = |text: &str| -> Vec<u16> { text.encode_utf16().collect() };
    let long_ascii = format!(
        "{}cat foo bar // http://a \\\\//b TNQP=v; aB! TAXI 12",
        "x".repeat(24)
    );
    let mut wide = units(&format!(
        "{}sk skx TNQP=v; foo bar cat aB! a\u{1f600}b ",
        "x".repeat(24)
    ));
    wide.extend([0x2030, 0x017f, 0x212a, 0x00a0, 0xd83d, 0xde00, 0x0a, 0x2028]);
    wide.extend(units("foo\n"));
    wide.extend([0xd83d, 0xde00, 0xd83d, 0xde00, 0xd83d]);
    let mut lone = units(&format!("{}ab cd; a?b", "y".repeat(24)));
    lone.extend([0xd83d, 0xde00, 0x2030, 0x017f, 0x212a, 0x00a0, 0x0a, 0x2028]);
    lone.extend([0xd83d, 0xde00, 0xd83d, 0xde00]);
    vec![
        Vec::new(),
        units("a"),
        units("ab"),
        vec![0x2030],
        vec![0x017f, 0x212a],
        vec![0x00a0],
        vec![0xd83d, 0xde00],
        vec![0xd83d],
        vec![0xde00],
        vec![0x0a, 0x2028],
        units(&long_ascii),
        wide,
        lone,
    ]
}

#[test]
fn start_scanner_patterns_match_without_hints() {
    let subjects = subjects();
    let mut heap = Heap::new();
    for &(pattern, bits) in PATTERNS {
        compare(&mut heap, pattern, bits, &subjects);
    }
    let many = (0..300)
        .map(|index| format!("a{index:03}"))
        .collect::<Vec<_>>()
        .join("|");
    let subject: Vec<u16> = vec![b'x' as u16; 24]
        .into_iter()
        .chain("a299".encode_utf16())
        .collect();
    compare(&mut heap, &many, 0, std::slice::from_ref(&subject));
    let units: Vec<u16> = many.encode_utf16().collect();
    let compiled =
        CompiledRegExp::compile_with(&units, Flags(0), Vec::new()).expect("many alternatives");
    let id = heap.strings.intern_utf16(&subject);
    let found = compiled.exec_heap(&mut heap, id, 24).expect("many match");
    assert_eq!(found.range, 24..28, "many alternatives match");
}

#[test]
fn start_scanner_edge_cases_match_v8() {
    check(
        r#"("x".repeat(24)+"http://a \\\\//b c//ok").match(/(^|[^\\:])\/\/.*/g).join("|")"#,
        "c//ok",
    );
    check(
        r#"("//top\n"+"x".repeat(24)).match(/(^|[^\\:])\/\/.*/g).join("|")"#,
        "//top",
    );
    check(
        r#"("a"+"x".repeat(24)+"ab").match(/(^a|ab)/g).join("|")"#,
        "a|ab",
    );
    check(
        r#"("x".repeat(24)+"ab"+"y".repeat(24)+"cd").match(/(?:$|)ab|cd/g).join("|")"#,
        "ab|cd",
    );
    check(
        concat!(
            r#"("a".repeat(24)+"\u017f\u212ax").search(/skx/iu)+","+"#,
            r#"("a".repeat(24)+"\u017f\u212ax").search(/skx/i)+","+"#,
            r#"("a".repeat(24)+"\u017f\u212a").search(/sk/iu)"#,
        ),
        "24,-1,24",
    );
    check(
        concat!(
            r#"var s="x".repeat(24)+"a\u{1F600}b";"#,
            r#"[s.search(/a.b/u),s.search(/.b/u),s.match(/a.b/u)[0].length].join(",")"#,
        ),
        "24,25,4",
    );
    check(
        concat!(
            r#"var s="x".repeat(24)+"\u{1F600}b",r=/(.)b/gu;"#,
            r#"r.lastIndex=25;var m=r.exec(s);"#,
            r#"[m.index,m[0].length,m[1].codePointAt(0)].join(",")"#,
        ),
        "24,3,128512",
    );
    check(
        concat!(
            r#"("a".repeat(24)+"aB"+"c".repeat(24)+"!").match("#,
            r#"/[a-z][A-Z]|[A-Z]{2}[a-z]|[0-9][a-zA-Z]|[a-zA-Z][0-9]|[^a-zA-Z0-9 ]/g"#,
            r#").join("|")"#,
        ),
        "aB|!",
    );
    check(
        concat!(
            r#"var s="x".repeat(24)+"\nfoo"+"y".repeat(24)+"\u2028foo",r=/^foo/gm,a=[],m;"#,
            r#"while(m=r.exec(s))a.push(m.index);a.join(",")"#,
        ),
        "25,53",
    );
    check(
        r#"("x".repeat(24)+"target"+"y".repeat(24)+"pretarget").search(/(?<=pre)target/)"#,
        "57",
    );
    check(
        concat!(
            r#"("a".repeat(24)+" ; "+"b".repeat(24)+";").split(/\s?;\s?/)"#,
            r#".map(function(x){return x.length}).join(",")"#,
        ),
        "24,24,0",
    );
    check(
        r#"("a".repeat(32)).search(/\u00a0/)+","+("a".repeat(24)+"\u00a0b").search(/\u00a0/)"#,
        "-1,24",
    );
    check(
        concat!(
            r#"var re17=/(^|[^\\])"\\\/Qngr\((-?[0-9]+)\)\\\/"/g,a="a".repeat(30)"#,
            r#"+"\u2030"+"b".repeat(30),b=a+'x"\\/Qngr(-42)\\/"z';"#,
            r#"[a.replace(re17,"").length,b.replace(re17,"").length,"#,
            r#"(b.match(re17)||[]).join("|")].join(",")"#,
        ),
        "61,62,x\"\\/Qngr(-42)\\/\"",
    );
}
