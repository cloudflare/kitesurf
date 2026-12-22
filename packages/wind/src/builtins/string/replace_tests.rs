// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text patterns: the results of `replace`, `replaceAll` and `split`, and every way in which
//! an argument can make them leave the short path.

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
    check(
        "const big = 'ab'.repeat(1 << 20), errors = []; let rope = 'x';
        while (rope.length < 2 ** 28) rope += rope;
        for (const run of [() => big.replace('a', \"$'\".repeat(1 << 8)),
            () => 'ab'.replace('b', () => rope)])
            try { run() } catch (e) { errors.push(e instanceof RangeError && e.message) }
        return errors.join() === 'Invalid string length,Invalid string length'",
    );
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
