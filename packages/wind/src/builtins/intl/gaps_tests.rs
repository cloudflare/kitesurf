// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::eval_fresh;

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn catches(source: &str) -> String {
    eval(&format!(
        "(function(){{ try {{ {source}; return 'none'; }} catch (e) {{ return e.name; }} }})()"
    ))
}

#[test]
fn date_to_locale_string_invalid_time() {
    for method in ["toLocaleString", "toLocaleDateString", "toLocaleTimeString"] {
        for value in ["NaN", "Infinity", "-Infinity"] {
            let source = format!("new Date({value}).{method}()");
            assert_eq!(eval(&source), "Invalid Date", "{source}");
        }
    }
    assert_ne!(
        eval("new Date(0).toLocaleDateString('en-US')"),
        "Invalid Date"
    );
}

#[test]
fn date_time_format_range_shares_datetime_date_prefix() {
    let script = "\
        var f = new Intl.DateTimeFormat('en-US', {timeZone: 'Pacific/Apia'});\n\
        var sep = new Intl.DateTimeFormat('en-US', {dateStyle: 'short'})\n\
            .formatRangeToParts(86400000, 366 * 86400000)\n\
            .find(function(p) { return p.type === 'literal' && p.source === 'shared'; }).value;\n\
        var d1 = new Temporal.PlainDate(2021, 8, 4), d2 = new Temporal.PlainDate(2021, 8, 5);\n\
        var dt1 = new Temporal.PlainDateTime(2021, 8, 4, 0, 30, 45);\n\
        var dt2 = new Temporal.PlainDateTime(2021, 8, 4, 23, 30, 45);\n\
        [f.formatRange(d1, d2), f.formatRange(dt1, dt2),\n\
         f.formatRangeToParts(d1, d2).map(function(p) { return p.source; }).join(','),\n\
         f.formatRangeToParts(dt1, dt2).map(function(p) { return p.source; }).join(','),\n\
         sep].join('|')";
    let result = eval(script);
    let fields: Vec<&str> = result.split('|').collect();
    let sep = fields[4];
    assert_eq!(fields[0], format!("8/4/2021{sep}8/5/2021"));
    assert_eq!(fields[1], format!("8/4/2021, 12:30:45 AM{sep}11:30:45 PM"));
    assert_eq!(
        fields[2],
        "startRange,startRange,startRange,startRange,startRange,shared,endRange,endRange,endRange,endRange,endRange"
    );
    assert_eq!(
        fields[3],
        "shared,shared,shared,shared,shared,shared,startRange,startRange,startRange,startRange,startRange,startRange,startRange,shared,endRange,endRange,endRange,endRange,endRange,endRange,endRange"
    );
}

#[test]
fn german_numeric_date_ignores_modified_string_split() {
    let script = "\
        String.prototype[Symbol.split] = function() { return ['x']; };\n\
        var s = new Intl.DateTimeFormat('de', {}).format(86400000);\n\
        delete String.prototype[Symbol.split];\n\
        s";
    assert_eq!(eval(script), "2.1.1970");
    assert_eq!(
        eval("new Intl.DateTimeFormat('en-US', {timeZone: 'UTC'}).format(86400000)"),
        "1/2/1970"
    );
}

#[test]
fn locale_canonicalization_and_likely_subtags() {
    let rows: &[(&str, &str, &str)] = &[
        ("aar-x-private", "aa-x-private", "aa-Latn-ET-x-private"),
        ("heb-x-private", "he-x-private", "he-Hebr-IL-x-private"),
        ("ces", "cs", "cs-Latn-CZ"),
        ("hy-arevela", "hy", "hy-Armn-AM"),
        ("hy-arevmda", "hyw", "hyw-Armn-AM"),
        ("art-lojban", "jbo", "jbo-Latn-001"),
        ("cel-gaulish", "xtg", "xtg"),
        ("zh-guoyu", "zh", "zh-Hans-CN"),
        ("zh-hakka", "hak", "hak-Hans-CN"),
        ("zh-xiang", "hsn", "hsn-Hans-CN"),
        ("art-lojban-fonipa", "jbo-fonipa", "jbo-Latn-001-fonipa"),
    ];
    for &(tag, canonical, maximized) in rows {
        let source = format!("new Intl.Locale('{tag}').toString()");
        assert_eq!(eval(&source), canonical, "{source}");
        let source = format!("new Intl.Locale('{tag}').maximize().toString()");
        assert_eq!(eval(&source), maximized, "{source}");
        let source = format!("new Intl.Locale('{tag}').minimize().minimize().toString()");
        let minimized = eval(&source);
        assert!(
            !minimized.contains("Latn-ET") || tag.starts_with("art"),
            "{source}"
        );
    }
    for tag in [
        "en-GB-oed",
        "i-ami",
        "sgn-BE-FR",
        "zh-min-nan",
        "zh-hakka-hakka",
    ] {
        let source = format!("new Intl.Locale('{tag}')");
        assert_eq!(catches(&source), "RangeError", "{source}");
    }
}

#[test]
fn numbering_system_digits_override_ascii() {
    let rows: &[(&str, &str)] = &[
        ("bhks", "𑱐"),
        ("mathbold", "𝟎"),
        ("segment", "🯰"),
        ("tamldec", "௦"),
        ("latn", "0"),
    ];
    for &(system, zero) in rows {
        let source =
            format!("new Intl.NumberFormat(undefined, {{numberingSystem: '{system}'}}).format(0)");
        assert_eq!(eval(&source), zero, "{source}");
    }
    assert_eq!(
        eval("new Intl.NumberFormat(undefined, {numberingSystem: 'notreal'}).format(5)"),
        "5"
    );
}

#[test]
fn segmenter_preserves_lone_surrogates() {
    let script = "\
        var s = new Intl.Segmenter(undefined, {granularity: 'grapheme'}).segment('\\udc00\\ud800');\n\
        var c = s.containing(0);\n\
        var u = new Intl.Segmenter(undefined, {granularity: 'grapheme'}).segment('\\ud800');\n\
        var cu = u.containing(0);\n\
        [c.input === '\\udc00\\ud800', c.segment === '\\udc00', c.index,\n\
         cu.input === '\\ud800', cu.segment === '\\ud800', cu.index,\n\
         s.containing(1).index, s.containing(1).segment === '\\ud800'].join('|')";
    assert_eq!(eval(script), "true|true|0|true|true|0|1|true");
    let breakable = "\
        var seg = new Intl.Segmenter(undefined, {granularity: 'grapheme'}).segment(' \\ud800');\n\
        [seg.containing(0).index, seg.containing(0).segment,\n\
         seg.containing(1).index, seg.containing(1).segment,\n\
         seg.containing(1).input === ' \\ud800'].join('|')";
    assert_eq!(eval(breakable), "0| |1|\u{fffd}|true");
}

#[test]
fn display_names_boxes_symbol_locales() {
    let script = "\
        var calls = [], symbol = Symbol();\n\
        Object.defineProperty(Symbol.prototype, 'length', {configurable: true, get: function() {\n\
            calls.push('length'); return 1;\n\
        }});\n\
        Object.defineProperty(Symbol.prototype, '0', {configurable: true, get: function() {\n\
            calls.push('0'); return 'en';\n\
        }});\n\
        new Intl.DisplayNames(symbol, {type: 'language'});\n\
        delete Symbol.prototype.length; delete Symbol.prototype[0];\n\
        calls.join(',')";
    assert_eq!(eval(script), "length,0");
    assert_eq!(
        eval("new Intl.DisplayNames(['fr'], {type: 'language'}).of('en')"),
        "English"
    );
}

#[test]
fn bound_getters_belong_to_their_own_object() {
    let source = "(() => {
        const at = (options) => new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', ...options });
        const year = at({ year: 'numeric' }), month = at({ month: 'long' });
        const [a, b] = [year.format, month.format];
        const number = new Intl.NumberFormat('en-US').format;
        return [a(0), b(0), a === year.format, a.name === '', a.length, number(1234)].join('|')
    })()";
    assert_eq!(eval(source), "1970|January|true|true|1|1,234");
}
