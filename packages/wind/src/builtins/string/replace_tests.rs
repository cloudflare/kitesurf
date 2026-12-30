// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text patterns: the results of `replace`, `replaceAll` and `split`, and every way in which
//! an argument can make them leave the short path.

use alloc::format;
use alloc::string::ToString;

fn check(source: &str) {
    let result = crate::eval_fresh(&format!("(() => {{ {source} }})()"));
    let result = result.unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

fn cases(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let result = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, *expected, "{source}");
    }
}

#[test]
fn text_patterns_replace_the_first_or_every_match() {
    cases(&[
        ("'a-b-c'.replace('-', '+')", "a+b-c"),
        ("'a-b-c'.replaceAll('-', '+')", "a+b+c"),
        ("'a-b-c'.replace('x', '+')", "a-b-c"),
        ("'aaaa'.replaceAll('aa', 'b')", "bb"),
        ("'aaa'.replaceAll('aa', 'b')", "ba"),
        ("'abc'.replace('', '-')", "-abc"),
        ("'abc'.replaceAll('', '-')", "-a-b-c-"),
        ("''.replaceAll('', '-') + ''.replace('', '+')", "-+"),
        ("'a.b*c'.replace('.', '').replace('*', '\\\\')", "ab\\c"),
        ("'abc'.replaceAll('b', '')", "ac"),
        (
            "'ab, '.repeat(40).replaceAll(', ', ';') === 'ab;'.repeat(40)",
            "true",
        ),
        ("'abc'.replace('b')", "aundefinedc"),
        ("'null'.replace(null, 1.5)", "1.5"),
        ("String.prototype.replaceAll.call(12321, 2, 0)", "10301"),
    ]);
}

#[test]
fn dollars_expand_like_in_a_match_without_groups() {
    cases(&[
        ("'abcd'.replace('bc', '[$&]')", "a[bc]d"),
        ("'abcd'.replace('bc', \"[$`|$'|$$]\")", "a[a|d|$]d"),
        ("'abab'.replaceAll('b', \"<$`$'>\")", "a<aab>a<aba>"),
        ("'abc'.replace('b', '$0$1$01$<x>$x')", "a$0$1$01$<x>$xc"),
        ("'abc'.replace('b', '$')", "a$c"),
        ("'abc'.replace('b', '$$$')", "a$$c"),
        ("'abc'.replace('b', '$$&')", "a$&c"),
        ("'abc'.replace('b', '$$$&$')", "a$b$c"),
        ("'a€c'.replace('€', \"$'$&é$`\")", "ac€éac"),
        (
            "'abc'.replace('b', ('x$' + '&' + 'y'.repeat(30)).slice(1, 5))",
            "abyyc",
        ),
    ]);
}

#[test]
fn units_outside_ascii_are_kept() {
    check(
        "const lone = '\\uD83D', pair = '😀';
        return 'é-ÿ'.replace('-', 'à') === 'éàÿ' && 'aéb'.replaceAll('é', '€') === 'a€b'
            && ('x' + pair).replace(lone, 'y') === 'xy\\uDE00'
            && pair.replaceAll('', '|') === '|\\uD83D|\\uDE00|'
            && pair.split('').join() === '\\uD83D,\\uDE00' && pair.split('\\uDE00')[0] === lone
            && 'a€b€c'.split('€').join() === 'a,b,c' && 'aéb'.split('é').join() === 'a,b'
            && 'Ã©'.split('é').length === 1 && 'é€é'.slice(0, 1).split('é').length === 2
            && 'abc'.split('€').join() === 'abc' && 'é'.replace('é', 'e') === 'e'",
    );
}

#[test]
fn split_cuts_text_at_text() {
    cases(&[
        (
            "JSON.stringify('a,b,,c,'.split(','))",
            "[\"a\",\"b\",\"\",\"c\",\"\"]",
        ),
        ("JSON.stringify('a, b, c'.split(', ', 2))", "[\"a\",\"b\"]"),
        (
            "JSON.stringify(['a,b'.split(',', 0), 'a,b'.split(',', -1), ''.split(','),
                ''.split('')])",
            "[[],[\"a\",\"b\"],[\"\"],[]]",
        ),
        (
            "JSON.stringify(['ab'.split(), 'ab'.split(undefined, 0), 'anullb'.split(null)])",
            "[[\"ab\"],[],[\"a\",\"b\"]]",
        ),
        ("'abc'.split('', 2).join()", "a,b"),
        ("('ab' + 'cd'.repeat(20)).split('').length", "42"),
        ("('word and '.repeat(30)).split(' and ').length", "31"),
        (
            "'k1=v1;k2=v2'.split(';').map((pair) => pair.split('='))
                .map(([k, v]) => ({ [k]: v })[k]).join()",
            "v1,v2",
        ),
    ]);
}

#[test]
fn empty_pattern_replaces_between_every_unit() {
    cases(&[
        ("'ab'.replaceAll('', '-')", "-a-b-"),
        ("'ab'.replaceAll('', '')", "ab"),
        ("'a'.repeat(5e6).replaceAll('', '').length", "5000000"),
        ("'a'.repeat(1000).replaceAll('', 'ab').length", "3002"),
    ]);
    check(
        "'use strict'; const log = [];
        const text = 'ab'.replaceAll('', function (...args) {
            log.push(args.join('|')); return '-'; });
        return text === '-a-b-' && log.join(';') === '|0|ab;|1|ab;|2|ab'",
    );
}

#[test]
fn functions_get_the_match_its_position_and_the_whole_text() {
    check(
        "'use strict'; const log = [];
        const text = 'a-b-c'.replaceAll('-', function (...args) {
            log.push(this === undefined, args.length, ...args);
            return { toString: () => [log.length].join() } });
        return text === 'a5b10c' && log.join() === 'true,3,-,1,a-b-c,true,3,-,3,a-b-c'",
    );
    check(
        "let calls = 0; const count = () => { calls++; return '$&' };
        return 'abc'.replace('x', count) === 'abc' && calls === 0
            && 'abc'.replace('b', count) === 'a$&c' && 'aa'.replaceAll('', count) === '$&a$&a$&'",
    );
    check(
        "let e1, e2; try { 'ab'.replace('b', () => { throw 7 }) } catch (e) { e1 = e }
        try { 'ab'.replace('b', () => Symbol()) } catch (e) { e2 = e }
        return e1 === 7 && e2 instanceof TypeError",
    );
}

#[test]
fn objects_are_converted_in_order_and_may_bring_their_own_method() {
    check(
        "const log = [], text = (name, value) => ({ toString() {
            log.push(name); for (let i = 0; i < 9; i++) log.concat([{ i }]); return value + '' } });
        const out = String.prototype.replace.call(text('this', 'a' + '-b'), text('search', '-'),
            text('with', '<$&>'));
        const parts = String.prototype.split.call(text('this', 'a' + '-b'), text('search', '-'),
            { valueOf() { log.push('limit'); return 1 } });
        return out === 'a<->b' && parts.join() === 'a' &&
            log.join() === 'this,search,with,this,limit,search'",
    );
    check(
        "const own = { [Symbol.replace]: (text, by) => `r(${text},${by})`,
            [Symbol.split]: (text, limit) => `s(${text},${limit})` };
        return 'abc'.replace(own, 'x') === 'r(abc,x)' && 'abc'.replaceAll(own, 'x') === 'r(abc,x)'
            && 'abc'.split(own, 3) === 's(abc,3)' && 'abc'.replace(new String('b'), 'x') === 'axc'
            && 'abc'.split(new String('b')).join() === 'a,c'",
    );
    check(
        "const set = (symbol) => Object.defineProperty(String.prototype, symbol,
            { configurable: true, get() { throw new Error('read') } });
        const run = () => ['a-b'.replace('-', '+'), 'a-b'.replaceAll('-', '+'),
            'a-b'.split('-')].join();
        const before = run(); set(Symbol.replace); set(Symbol.split);
        const after = run(); delete String.prototype[Symbol.replace];
        delete String.prototype[Symbol.split];
        return before === after && before === 'a+b,a+b,a,b'",
    );
    for source in [
        "String.prototype.replace.call(null, 'a', 'b')",
        "String.prototype.split.call(undefined, 'a')",
        "'a'.replace(Symbol(), 'b')",
        "'a'.replace('a', Symbol())",
        "'aaa'.replaceAll(/a/, 'b')",
    ] {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::error::ErrorKind::TypeError, "{source}");
    }
}

#[test]
fn the_length_limit_is_checked_before_copying() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.heap.strings.set_max_string_units(21);
    let caught = engine
        .eval_script(
            "const errors = [];
             for (const run of [() => 'abcdefghijkl'.replace('a', \"$'\"),
                 () => 'abcdefghijkl'.replace('b', () => 'xxxxxxxxxxxx'),
                 () => 'abcdefghijkl'.replaceAll('', \"$'\")])
                 try { run(); errors.push('no error') } catch (e) { errors.push(e instanceof RangeError && e.message === 'Invalid string length') }
             errors.join() === 'true,true,true'",
        )
        .expect("replace limit");
    assert_eq!(caught, "true");
}

#[test]
fn short_texts_are_replaced_like_long_ones() {
    let source = "const pad = 'x'.repeat(80), cases = [['a-b-c', '-', '+'], ['abc', '', '>'], ['abc', 'abc', ''],
            ['abc', 'z', 'y'], ['', '', 'q'], ['aab', 'ab', 'AB'], ['a-b', '-', '$&$&'], ['a-b', '-', '$'],
            ['a\\u00e9b', '\\u00e9', 'e'], ['a\\u4f60b', 'b', '\\u4f60'], ['a' + 'b', 'ab', 'long enough for a slot of its own']];
        cases.every(([text, from, to]) => text.replace(from, to) + pad === (text + pad).replace(from, to)
            || text.replace(from, to) === text && (text + pad).replace(from, to) === text + pad)
            + 'a-b-c'.replace('-', '+') + 'a-b'.replace('-', '$') + 'a-b'.replace('-', '$&$&')";
    assert_eq!(crate::eval_fresh(source).expect("eval"), "truea+b-ca$ba--b");
}

#[test]
fn split_single_byte_fast_path_and_boundary_replace_and_case() {
    cases(&[
        (
            "JSON.stringify('a,b,c,d'.split(','))",
            "[\"a\",\"b\",\"c\",\"d\"]",
        ),
        ("JSON.stringify('a,b,c,d'.split(',', 0))", "[]"),
        ("JSON.stringify('a,b,c,d'.split(',', 1))", "[\"a\"]"),
        ("JSON.stringify('a,b,c,d'.split(',', 2))", "[\"a\",\"b\"]"),
        ("JSON.stringify('a,b'.split(',', 2))", "[\"a\",\"b\"]"),
        ("JSON.stringify('a,b'.split(',', 5))", "[\"a\",\"b\"]"),
        ("JSON.stringify('a,b'.split(',', -1))", "[\"a\",\"b\"]"),
        ("JSON.stringify('a,b'.split(',', null))", "[]"),
        ("JSON.stringify('a,b'.split(',', 1.9))", "[\"a\"]"),
        ("JSON.stringify(',,,'.split(',', 2))", "[\"\",\"\"]"),
        ("JSON.stringify(''.split(',', 1))", "[\"\"]"),
        ("JSON.stringify('abc'.split(',', 1))", "[\"abc\"]"),
        (
            "'0123456789ABCD,0123456789ABCDE,x'.split(',').join('|')",
            "0123456789ABCD|0123456789ABCDE|x",
        ),
        ("'abcdefghij,'.repeat(5).split(',').length", "6"),
        (
            "'abcdefghij,'.repeat(5).split(',', 3).join('|')",
            "abcdefghij|abcdefghij|abcdefghij",
        ),
        (
            "'\\u00e9,\\u00e0,a,\\u00e9\\u00e0'.split(',').join('|')",
            "\u{e9}|\u{e0}|a|\u{e9}\u{e0}",
        ),
        ("'a\\u00e9b\\u00e9'.split('\\u00e9').join('|')", "a|b|"),
        (
            "(() => { const b = '0123456789,abcdefghij,'.repeat(5).slice(11, 100), \
             p = b.split(','); return [p.length, p[0], p[8], p.join(',') === b].join('|'); })()",
            "9|abcdefghij|a|true",
        ),
        ("'0123456789AB-D'.replace('-', 'C')", "0123456789ABCD"),
        ("'0123456789AB-DE'.replace('-', 'C')", "0123456789ABCDE"),
        (
            "'0123456789AB-DE'.replace('-', '\\u00e9')",
            "0123456789AB\u{e9}DE",
        ),
        (
            "'a'.replace('a', '') + '|' + 'ab'.replace('b', '') + '|' + '\\u00e9a'.replace('a', '')",
            "|a|\u{e9}",
        ),
        (
            "'a'.toLowerCase() + '|' + 'A'.toLowerCase() + '|' + '0123456789ABCD'.toLowerCase() \
             + '|' + '0123456789ABCDE'.toLowerCase()",
            "a|a|0123456789abcd|0123456789abcde",
        ),
    ]);
}

#[test]
fn replace_first_short_ascii_edge_cases_and_fuel() {
    cases(&[
        ("'a-b-c'.replace('-', '+')", "a+b-c"),
        ("'abc'.replace('-', '+')", "abc"),
        ("'a-b'.replace('-', '$')", "a$b"),
        ("'a-b'.replace('-', '')", "ab"),
        ("'a-'.replace('-', '')", "a"),
        ("'a'.replace('a', 'b')", "b"),
        ("'a\\0b'.replace('\\0', '!')", "a!b"),
        ("'abc'.replace('\\0', '!')", "abc"),
        ("'a-b'.replace('-', '\\0').charCodeAt(1)", "0"),
        ("'0123456789-z'.replace('-', '+')", "0123456789+z"),
        ("'0123456789a-z'.replace('-', '+')", "0123456789a+z"),
    ]);
    let mut engine = crate::Engine::new().expect("engine");
    let script = r#"
        let total = 0;
        for (let i = 0; i < 1000; i++) {
            total += "a-b-c".replace("-", "+").length;
        }
        total;
    "#;
    engine.realm_mut().vm.reset_fuel(50);
    let error = engine.eval_script(script).expect_err("fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}

#[test]
fn medium_replace_handles_equal_shorter_longer_and_non_ascii_to_ascii() {
    let source = r#"
        (() => {
            const base = "abcdefghijklmnopqrstuvwxyz0123456789".repeat(8);
            let ok = true;
            for (let len = 13; len <= 260; len++) {
                const positions = [0, len - 3, (len - 3) >> 1];
                for (const at of positions) {
                    const prefix = base.slice(0, at);
                    const suffix = base.slice(at, len - 3);
                    const text = prefix + "fox" + suffix;
                    if (text.length !== len) { ok = false; break; }
                    if (text.replace("fox", "cat") !== prefix + "cat" + suffix) {
                        ok = false; break;
                    }
                    if (text.replace("fox", "x") !== prefix + "x" + suffix) {
                        ok = false; break;
                    }
                    if (text.replace("fox", "elephant") !== prefix + "elephant" + suffix) {
                        ok = false; break;
                    }
                    if (text.replace("~", "x") !== text) { ok = false; break; }
                }
            }
            return ok && "café".replace("é", "e") === "cafe"
                && "éa".replace("é", "") === "a";
        })()
    "#;
    assert_eq!(crate::eval_fresh(source).expect("medium replace"), "true");

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var medium = 'abcdefghijklmnopqrst';")
        .expect("limit setup");
    engine.realm_mut().vm.heap.strings.set_max_string_units(30);
    let wrapped = "(function(){try{medium.replace('abc','xxxxxxxxxxxxxxxxxxxxxx');return 'no error'}catch(e){return (e instanceof RangeError)+'|'+e.message}})()";
    assert_eq!(
        engine.eval_script(wrapped).expect("limit"),
        "true|Invalid string length"
    );

    let mut engine = crate::Engine::new().expect("engine");
    let script = r#"
        let total = 0;
        for (let i = 0; i < 1000; i++) {
            total += "abcdefghijklmnopqrstuvwxyzfox0123456789abcdefghijklmnopqrstuvwxyz".replace("fox", "cat").length;
        }
        total;
    "#;
    engine.realm_mut().vm.reset_fuel(50);
    let error = engine.eval_script(script).expect_err("fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}
