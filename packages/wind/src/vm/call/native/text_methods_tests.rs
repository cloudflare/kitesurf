// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::counters::{Event, total};
use crate::{Engine, eval_fresh};

use super::run;

#[test]
fn text_methods_and_array_at_shortcuts_match_v8() {
    let source = r##"(() => {
        const tagErr = (f) => { try { f(); return "F"; } catch (e) { return e.name; } };
        const text = "The quick brown fox jumps over the lazy dog, then rests.";
        const rope = "a".repeat(20) + "b".repeat(20);
        const path = "/products/shoes/running/index.html?color=red&size=42";
        const sub = [
            text.substring(0, 5),
            text.substring(12, 4),
            text.substring(4),
            text.substring(),
            text.substring(undefined, 5),
            text.substring(50, undefined),
            text.substring(-5, 3),
            text.substring(50, 999),
            text.substring(4, 4),
            text.substring(0, text.length) === text,
            text.substring(NaN, 3),
            text.substring(1.9, 4.9),
            "a\u{1F600}b".substring(1, 3) === "\u{1F600}",
            "cr\u00e8me".substring(1, 4),
            rope.substring(18, 22),
            String.prototype.substring.call(12345, 1, 4),
        ].join("|");
        const rep = [
            "ab".repeat(0),
            "ab".repeat(1),
            "".repeat(5),
            "ab".repeat(4),
            "x".repeat(16),
            "ab".repeat(8),
            "\u00e9".repeat(3),
            "a\u00e9".repeat(7).length,
            "\u{1F600}".repeat(2) === "\u{1F600}\u{1F600}",
            ("a".repeat(10) + "b".repeat(10)).repeat(2).length,
            "ab".repeat(),
            "ab".repeat(undefined),
            "ab".repeat(1.9),
            String.prototype.repeat.call(12, 3),
            tagErr(() => "a".repeat(-1)),
            tagErr(() => "a".repeat(Infinity)),
            tagErr(() => "ab".repeat(0x10000000)),
        ].join("|");
        let padCalled = 0;
        const pad = [
            String(7).padStart(4, "0"),
            String(42).padStart(4, "0"),
            "hi".padStart(5),
            "hi".padStart(5, undefined),
            "x".padStart(6, "ab"),
            "x".padStart(16, "0"),
            "x".padStart(16, "abc"),
            "x".padStart(5, "\u00e9"),
            "x".padStart(16, "\u00e9").length,
            "x".padStart(2, "a\u00e9"),
            "x".padStart(15, "a".repeat(14) + "\u00e9") === "a".repeat(14) + "x",
            "x".padStart(3, "\u{1F600}") === "\u{1F600}x",
            "abc".padStart(2, { toString() { padCalled++; return "0"; } }),
            padCalled,
            "abc".padStart(10, ""),
            "abc".padStart(0x7fffffff, ""),
            "abc".padStart(-5, "0"),
            "abc".padStart(),
            "7".padStart(3, 0),
            tagErr(() => "a".padStart(0x7fffffff, "0")),
        ].join("|");
        const rpl = [
            path.replaceAll("/", ":"),
            "a/b/c".replaceAll("/", ":"),
            "abcdef".replaceAll("/", ":"),
            "\u00e9".repeat(16).replaceAll("\u00e9", "a") === "a".repeat(16),
            "a-b-c".replaceAll("-", ""),
            "a-b-c".replaceAll("-", "--"),
            "aaaa".replaceAll("aa", "b"),
            "aaa".replaceAll("aa", "b"),
            "ab, ".repeat(4).replaceAll(", ", ";"),
            "hello world".replaceAll("xyz", "!"),
            "ab".replaceAll("", "-"),
            "a-b".replaceAll("-", "$$&$'"),
            "a-b".replaceAll("-", (m, i) => m + i),
            "a-b".replaceAll(/-/g, "+"),
            tagErr(() => "a-b".replaceAll(/-/, "+")),
            "a\u{1F600}b\u{1F600}c".replaceAll("\u{1F600}", "!"),
            ("a/".repeat(8) + "b/".repeat(8)).replaceAll("/", ":"),
        ].join("|");
        const cat = [
            "abc".concat(),
            "abc".concat("d"),
            "The quick brown fox".concat("a", "b"),
            "ab".concat("c", "d"),
            ("a".repeat(15)).concat("b".repeat(15), "c".repeat(15)).length,
            "a".concat("b", "c", "d"),
            "".concat("a", "b"),
            "a".concat("", "b"),
            "a".concat("b", ""),
            "n=".concat(1, true),
            "a".concat("\u{1F600}", "b") === "a\u{1F600}b",
            String.prototype.concat.call(12, "3", "4"),
        ].join("|");
        const fcp = [
            String.fromCodePoint(),
            String.fromCodePoint(0).charCodeAt(0),
            String.fromCodePoint(65),
            String.fromCodePoint(127).charCodeAt(0),
            String.fromCodePoint(0xe9),
            String.fromCodePoint(0x20ac),
            String.fromCodePoint(128512) === "\u{1F600}",
            String.fromCodePoint(0x10ffff).length,
            String.fromCodePoint(65, 128512, 66) === "A\u{1F600}B",
            String.fromCodePoint(-0).charCodeAt(0),
            String.fromCodePoint({ valueOf() { return 66; } }),
            tagErr(() => String.fromCodePoint(-1)),
            tagErr(() => String.fromCodePoint(0x110000)),
            tagErr(() => String.fromCodePoint(1.5)),
            tagErr(() => String.fromCodePoint(NaN)),
            tagErr(() => String.fromCodePoint(Infinity)),
        ].join("|");
        Object.prototype[1] = "proto";
        Object.prototype[5] = "oob";
        const holeHit = [10, , 30].at(-2);
        const oobHit = [10, , 30].at(5);
        delete Object.prototype[1];
        delete Object.prototype[5];
        const dictArr = [10];
        Object.defineProperty(dictArr, "0", { get() { return 99; }, enumerable: true });
        const sparseArr = [];
        sparseArr[2000] = 42;
        const extraArr = [1, 2, 3];
        extraArr.extra = true;
        const aat = [
            [10, 20, 30, 40].at(-1),
            [10, 20, 30].at(0),
            [10, 20, 30, 40].at(0),
            [10, 20, 30, 40].at(4),
            [10, 20, 30, 40].at(-5),
            [10, 20, 30].at(-3),
            ["a", 10].at(1),
            ["a", 7, 8].at(1),
            ["a", 7, 8].at(2),
            [1.5, 3.5].at(-1),
            ["only"].at(0),
            [].at(0),
            ["a", "b", "c"].at(-1),
            ["only"].at(1),
            [].at(-1),
            holeHit,
            oobHit,
            (() => {
                try { [].at({ valueOf() { throw new RangeError("boom"); } }); return "F"; }
                catch (e) { return e.name; }
            })(),
            dictArr.at(0),
            sparseArr.at(-1),
            Object.freeze([4, 5, 6]).at(-1),
            extraArr.at(-1),
            [10, 20, 30].at(-1.9),
            [10, 20, 30].at(NaN),
            Array.prototype.at.call({ length: 2, 1: "x" }, -1),
        ].join("|");
        return [sub, rep, pad, rpl, cat, fcp, aat].join("\n");
    })()"##;
    assert_eq!(
        eval_fresh(source).expect("text methods and array at"),
        concat!(
            "The q|quick br|quick brown fox jumps over the lazy dog, then rests.|The quick brown fox jumps over the lazy dog, then rests.|The q|rests.|The|rests.||true|The|he |true|rèm|aabb|234\n",
            "|ab||abababab|xxxxxxxxxxxxxxxx|abababababababab|ééé|14|true|40|||ab|121212|RangeError|RangeError|RangeError\n",
            "0007|0042|   hi|   hi|ababax|000000000000000x|abcabcabcabcabcx|ééééx|16|ax|true|true|abc|0|abc|abc|abc|abc|007|RangeError\n",
            ":products:shoes:running:index.html?color=red&size=42|a:b:c|abcdef|true|abc|a--b--c|bb|ba|ab;ab;ab;ab;|hello world|-a-b-|a$&bb|a-1b|a+b|TypeError|a!b!c|a:a:a:a:a:a:a:a:b:b:b:b:b:b:b:b:\n",
            "abc|abcd|The quick brown foxab|abcd|45|abcd|ab|ab|ab|n=1true|true|1234\n",
            "|0|A|127|é|€|true|2|true|0|B|RangeError|RangeError|RangeError|RangeError|RangeError\n",
            "40|10|10|||10|10|7|8|3.5|only||c|||proto||RangeError|99|42|6|3|30|10|x",
        )
    );

    let overrides = r##"(() => {
        const out = [];
        let saved = String.prototype.substring;
        String.prototype.substring = () => "S1";
        out.push("hello".substring(1, 3));
        String.prototype.substring = saved;
        out.push("hello".substring(1, 3));

        saved = String.prototype.repeat;
        String.prototype.repeat = () => "S3";
        out.push("a".repeat(3));
        String.prototype.repeat = saved;
        out.push("a".repeat(3));

        saved = String.prototype.padStart;
        String.prototype.padStart = () => "S4";
        out.push("a".padStart(3, "0"));
        String.prototype.padStart = saved;
        out.push("a".padStart(3, "0"));

        saved = String.prototype.replaceAll;
        String.prototype.replaceAll = () => "S5";
        out.push("a-b".replaceAll("-", ":"));
        String.prototype.replaceAll = saved;
        out.push("a-b".replaceAll("-", ":"));

        saved = String.prototype.concat;
        String.prototype.concat = () => "S6";
        out.push("a".concat("bc"));
        String.prototype.concat = saved;
        out.push("a".concat("bc"));

        saved = String.fromCodePoint;
        String.fromCodePoint = () => "S7";
        out.push(String.fromCodePoint(65));
        String.fromCodePoint = saved;
        out.push(String.fromCodePoint(65));

        saved = Array.prototype.at;
        Array.prototype.at = () => "S8";
        out.push([1, 2, 3].at(-1));
        Array.prototype.at = saved;
        out.push([1, 2, 3].at(-1));
        return out.join("|");
    })()"##;
    assert_eq!(
        eval_fresh(overrides).expect("method overrides"),
        "S1|el|S3|aaa|S4|00a|S5|a:b|S6|abc|S7|A|S8|3"
    );

    let wide = r##"(() => {
        const wide = "\u2603".repeat(4200) + "needle" + "\u2603".repeat(200)
            + "needle" + "\u2603".repeat(100);
        return [
            wide.indexOf("needle"),
            wide.indexOf("needle", 4201),
            wide.indexOf("needle", 4407),
            wide.indexOf("\u2603needle"),
            wide.lastIndexOf("needle"),
            wide.lastIndexOf("needle", 4405),
            wide.lastIndexOf("needle", 4199),
            wide.lastIndexOf("\u2603needle"),
        ].join("|");
    })()"##;
    assert_eq!(
        eval_fresh(wide).expect("wide indexOf and lastIndexOf"),
        "4200|4406|-1|4199|4406|4200|-1|4405"
    );

    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            r#"var text = "The quick brown fox jumps over the lazy dog, then rests.",
               path = "/products/shoes/running/index.html?color=red&size=42",
               nums = [10, 20, 30, 40];
               function spin(n) {
                   var s = 0;
                   for (var i = 0; i < n; i++) {
                       s += text.substring(i & 7, 16).length;
                       s += "ab".repeat(8).length;
                       s += String(i & 31).padStart(4, "0").length;
                       s += path.replaceAll("/", ":").length;
                       s += text.concat("a", "b").length;
                       s += String.fromCodePoint(128512).length;
                       s += nums.at(-1);
                   }
                   return s;
               }"#,
        );
        run(&mut engine, "spin(8)");
        let before = total(Event::BuiltinCall);
        run(&mut engine, "spin(8)");
        assert_eq!(total(Event::BuiltinCall), before);
    }
}

#[cfg(feature = "annex-b")]
#[test]
fn substr_shortcut_and_override_match_v8() {
    let source = r##"(() => {
        const text = "The quick brown fox jumps over the lazy dog, then rests.";
        const rope = "a".repeat(20) + "b".repeat(20);
        return [
            text.substr(4, 5),
            text.substr(-6, 5),
            text.substr(-99, 3),
            text.substr(50),
            text.substr(50, undefined),
            text.substr(4, -1),
            text.substr(4, 0),
            text.substr(50, 999),
            text.substr(0, text.length) === text,
            text.substr(NaN, 3),
            text.substr(1.9, 3.9),
            "a\u{1F600}b".substr(1, 2) === "\u{1F600}",
            "cr\u00e8me".substr(2, 3),
            rope.substr(18, 4),
            String.prototype.substr.call(12345, 1, 3),
        ].join("|");
    })()"##;
    assert_eq!(
        eval_fresh(source).expect("substr"),
        "quick|rests|The|rests.|rests.|||rests.|true|The|he |true|ème|aabb|234"
    );

    let overrides = r##"(() => {
        const saved = String.prototype.substr;
        String.prototype.substr = () => "S2";
        const over = "hello".substr(1, 2);
        String.prototype.substr = saved;
        return over + "|" + "hello".substr(1, 2);
    })()"##;
    assert_eq!(eval_fresh(overrides).expect("substr override"), "S2|el");

    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            r#"var text = "The quick brown fox jumps over the lazy dog, then rests.";
               function spin(n) {
                   var s = 0;
                   for (var i = 0; i < n; i++) s += text.substr(4, 8).length;
                   return s;
               }"#,
        );
        run(&mut engine, "spin(8)");
        let before = total(Event::BuiltinCall);
        run(&mut engine, "spin(8)");
        assert_eq!(total(Event::BuiltinCall), before);
    }
}

#[test]
fn text_methods_respect_fuel_without_double_charging() {
    let mut engine = Engine::new().expect("engine");
    for (source, fuel) in [
        (r#""ab".repeat(5000)"#, 200),
        (r#""x".padStart(5000, "0")"#, 100),
        (r#"("a/".repeat(500)).replaceAll("/", ":")"#, 50),
    ] {
        engine.realm_mut().vm.reset_fuel(fuel);
        assert!(engine.eval_script(source).is_err(), "{source}");
        engine.realm_mut().vm.reset_fuel(u64::MAX);
    }
    for (short, full) in [
        (
            r#""\u{1F600}".repeat(20)"#,
            r#"Reflect.apply(String.prototype.repeat, "\u{1F600}", [20])"#,
        ),
        (
            r#""\u{1F600}".padStart(20, "0")"#,
            r#"Reflect.apply(String.prototype.padStart, "\u{1F600}", [20, "0"])"#,
        ),
    ] {
        let mut spend = |source: &str| {
            engine.realm_mut().vm.reset_fuel(10_000);
            let result = engine.eval_script(source);
            let fuel = engine.realm().vm.fuel;
            engine.realm_mut().vm.reset_fuel(u64::MAX);
            (result.map_err(|error| error.kind), fuel)
        };
        assert_eq!(spend(short), spend(full), "{short}");
    }
}

#[test]
fn repeat_pad_start_concat_and_template_nursery_edge_cases() {
    use alloc::format;

    let repeat_source = r##"(() => {
        const tagErr = (f) => { try { f(); return "F"; } catch (e) { return e.name; } };
        const rep = [
            ["a".repeat(32).length, "a".repeat(32).slice(0, 2), "a".repeat(32).slice(-2)],
            ["ab".repeat(16).length, "ab".repeat(16).slice(0, 4), "ab".repeat(16).slice(-4)],
            ["ab".repeat(17).length, "ab".repeat(17).slice(0, 4), "ab".repeat(17).slice(-4)],
            ["ab".repeat(128).length, "ab".repeat(128).slice(0, 4), "ab".repeat(128).slice(-4)],
            ["abc".repeat(20).length, "abc".repeat(20).slice(0, 6), "abc".repeat(20).slice(-6)],
            ["hello".repeat(10).length, "hello".repeat(10).slice(0, 5), "hello".repeat(10).slice(-5)],
            ["\u00e9".repeat(20).length, "\u00e9".repeat(20).slice(0, 2), "\u00e9".repeat(20).slice(-2)],
            ["\u{1F600}".repeat(20).length, "\u{1F600}".repeat(20).charCodeAt(0), "\u{1F600}".repeat(20).charCodeAt(39)],
            ["xxabxx".slice(2, 4).repeat(16).length, "xxabxx".slice(2, 4).repeat(16).slice(0, 4), "xxabxx".slice(2, 4).repeat(16).slice(-4)],
            ["ab".repeat(16).repeat(2).length, "ab".repeat(16).repeat(2).slice(0, 4), "ab".repeat(16).repeat(2).slice(-4)],
            "ab".repeat(0),
            "ab".repeat(1),
            tagErr(() => "a".repeat(-1)),
            tagErr(() => "a".repeat(0x20000000)),
        ];
        return rep.map(v => Array.isArray(v) ? v.join(",") : v).join(";");
    })()"##;
    assert_eq!(
        eval_fresh(repeat_source).expect("repeat cases"),
        "32,aa,aa;32,abab,abab;34,abab,abab;256,abab,abab;60,abcabc,abcabc;50,hello,hello;20,\u{e9}\u{e9},\u{e9}\u{e9};40,55357,56832;32,abab,abab;64,abab,abab;;ab;RangeError;RangeError"
    );

    let pad_source = r##"(() => {
        const pad = [
            "7".padStart(4, "0"),
            "7".padStart(12, "0").length,
            "7".padStart(13, "0").length,
            "7".padStart(32, "0").length,
            "7".padStart(256, "0").length,
            "7".padStart(257, "0").length,
            "7".padStart(257, "0").slice(0, 2),
            "7".padStart(257, "0").slice(-2),
            "x".padStart(10, "ab"),
            "x".padStart(16, "abc"),
            "x".padStart(20, "\u00e9").length,
            "x".padStart(20, "\u00e9").slice(0, 2),
            "x".padStart(20, "\u00e9").slice(-2),
            "x".padStart(20, "\u{1F600}").length,
            "x".padStart(20, "\u{1F600}").charCodeAt(0),
            "x".padStart(20, "\u{1F600}").charCodeAt(1),
            "x".padStart(20, "\u{1F600}").charCodeAt(18),
            "x".padStart(20, "\u{1F600}").charCodeAt(19),
            "x".padStart(10, ""),
            "x".padStart(10, undefined).length,
            "x".padStart(10, undefined).charCodeAt(0),
            "x".padStart(10, undefined).charCodeAt(9),
            "".padStart(1, "0"),
        ];
        return pad.join("|");
    })()"##;
    assert_eq!(
        eval_fresh(pad_source).expect("padStart cases"),
        "0007|12|13|32|256|257|00|07|ababababax|abcabcabcabcabcx|20|\u{e9}\u{e9}|\u{e9}x|20|55357|56832|55357|120|x|10|32|120|0"
    );

    let concat_source = r##"(() => {
        const log = [];
        const a = { toString() { log.push("a"); return "A"; } };
        const b = { toString() { log.push("b"); return "B"; } };
        const c = { toString() { log.push("c"); return "C"; } };
        const long = "x".repeat(40).concat("a", "b");
        return [
            "a".concat(),
            "a".concat("b"),
            "a".concat("b", "c"),
            "a".concat("b", "c", "d"),
            long.length,
            long.slice(0, 2),
            long.slice(-2),
            "caf\u00e9".concat("!", "\u03b1"),
            "x".concat(a, b, c),
            log.join(","),
        ].join("|");
    })()"##;
    assert_eq!(
        eval_fresh(concat_source).expect("concat cases"),
        "a|ab|abc|abcd|42|xx|ab|caf\u{e9}!\u{3b1}|xABC|a,b,c"
    );

    let template_source = r##"(() => {
        const log = [];
        const a = { toString() { log.push("a"); return "A"; } };
        const b = { toString() { log.push("b"); return "B"; } };
        const c = { toString() { log.push("c"); return "C"; } };
        const str = `${"pre"}-${1}-${true}-${null}-${undefined}-${"x".repeat(20)}`;
        const order = `${a.toString()}${b.toString()}${c.toString()}`;
        let err = "";
        try { `${a.toString()}-${Symbol("s")}`; } catch (e) { err = e.name; }
        return [str.slice(0, 26), str.slice(26).length, str.slice(26, 30), order, err, log.join(",")].join("|");
    })()"##;
    assert_eq!(
        eval_fresh(template_source).expect("template cases"),
        "pre-1-true-null-undefined-|20|xxxx|ABC|TypeError|a,b,c,a"
    );

    let mut engine = Engine::new().expect("engine");
    engine.eval_script("var kept = [];").expect("setup");
    for chunk in 0..11 {
        let start = chunk * 5000;
        let end = start + 5000;
        let source = format!(
            "for (let i = {start}; i < {end}; i++) {{ const s = `p-${{'x'.repeat(20)}}-${{i}}`; if (i % 1000 === 0) kept.push(s); }}"
        );
        engine.eval_script(&source).expect("chunk");
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        if chunk % 3 == 2 {
            engine
                .realm_mut()
                .vm
                .collect_garbage(&mut crate::DefaultHost);
        }
    }
    let check = r#"(() => {
        if (kept.length !== 55) return "bad length " + kept.length;
        for (let k = 0; k < kept.length; k++) {
            const i = k * 1000;
            if (kept[k] !== `p-${"x".repeat(20)}-${i}`) return "bad " + k;
        }
        return "ok";
    })()"#;
    assert_eq!(engine.eval_script(check).expect("check"), "ok");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
