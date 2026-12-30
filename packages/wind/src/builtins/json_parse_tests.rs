// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::AtomTable;
use crate::builtins::json_codec::json_parse_into_heap;
use crate::heap::Heap;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn parse_error_message(json: &str) -> String {
    let source =
        format!("var m = ''; try {{ JSON.parse('{json}') }} catch (e) {{ m = e.message }} m");
    eval(&source)
}

#[test]
fn parse_borrows_and_restores_ascii_strings_slices_ropes_and_errors() {
    assert_eq!(
        eval(
            "var s = '{\"alpha\":1,\"beta\":[2,3],\"gamma\":\"long-string-value-here\"}'; var o = JSON.parse(s); [s === '{\"alpha\":1,\"beta\":[2,3],\"gamma\":\"long-string-value-here\"}', o.alpha, o.beta.join(','), o.gamma].join('|')"
        ),
        "true|1|2,3|long-string-value-here"
    );
    assert_eq!(
        eval(
            "var s = '{\"alpha\":1,\"broken\":01,\"tail\":\"aaaaaaaaaaaaaaaaaaaa\"}'; var msg = ''; try { JSON.parse(s); } catch (e) { msg = e.name + ':' + e.message; } (s === '{\"alpha\":1,\"broken\":01,\"tail\":\"aaaaaaaaaaaaaaaaaaaa\"}') + '|' + msg"
        ),
        "true|SyntaxError:Unexpected number in JSON at position 21 (line 1 column 22)"
    );
    assert_eq!(
        eval(
            "var s = '{\"alpha\":123456,\"beta\":\"hello-world-long\"}'; var seen = ''; var o = JSON.parse(s, function(k, v, ctx) { if (k === 'alpha') seen = s + '|' + ctx.source; return v; }); seen + '|' + o.beta"
        ),
        "{\"alpha\":123456,\"beta\":\"hello-world-long\"}|123456|hello-world-long"
    );
    let x80 = "x".repeat(80);
    let slice = format!(
        "var s = 'PREFIX{{\"v\":42,\"p\":\"{x80}\"}}'; var j = s.slice(6); var o = JSON.parse(j); [s === 'PREFIX{{\"v\":42,\"p\":\"{x80}\"}}', j === '{{\"v\":42,\"p\":\"{x80}\"}}', o.p.length, o.v].join('|')"
    );
    assert_eq!(eval(&slice), "true|true|80|42");
    let rope = "var part = 'y'.repeat(30); var s = '{\"a\":123456,\"s\":\"' + part + '\"}'; var o = JSON.parse(s); [s === '{\"a\":123456,\"s\":\"' + part + '\"}', o.s.length, o.a].join('|')";
    assert_eq!(eval(rope), "true|30|123456");
    assert_eq!(
        eval(
            r#"[JSON.parse('0'), JSON.parse('5'), JSON.parse('"caf\u00e9"'), JSON.parse('"\ud800"').charCodeAt(0)].join('|')"#
        ),
        "0|5|caf\u{e9}|55296"
    );
}

#[test]
fn parse_numbers_fast_int_boundaries_and_floats() {
    assert_eq!(
        eval(
            "[1/JSON.parse('0') === Infinity, 1/JSON.parse('-0') === -Infinity, 1/JSON.parse('0.0') === Infinity, 1/JSON.parse('-0.0') === -Infinity, JSON.parse('2147483647'), JSON.parse('-2147483648'), JSON.parse('2147483648'), JSON.parse('-2147483649'), JSON.parse('9999999999'), JSON.parse('-9999999999'), JSON.parse('9007199254740993'), JSON.parse('1e400'), JSON.parse('-1e400')].join('|')"
        ),
        "true|true|true|true|2147483647|-2147483648|2147483648|-2147483649|9999999999|-9999999999|9007199254740992|Infinity|-Infinity"
    );
    let mut heap = Heap::new();
    let mut atoms = AtomTable::new();
    let mut parse =
        |input: &str| json_parse_into_heap(input, &mut heap, &mut atoms, None, None).expect("json");
    assert!(parse("2147483647").is_i32());
    assert!(parse("-2147483648").is_i32());
    assert!(parse("-0").is_f64());
    assert!(parse("2147483648").is_f64());
    assert!(parse("-2147483649").is_f64());
}

#[test]
fn parse_shape_cache_hits_mismatches_nested_and_special_keys() {
    assert_eq!(
        eval(
            r#"JSON.parse('[{"i":1,"n":{"x":10,"y":20},"s":"a"},{"i":2,"n":{"x":30,"y":40},"s":"b"},{"i":3,"n":{"x":50,"y":60},"s":"c"},{"i":4,"n":{"x":70,"y":80},"s":"d"},{"i":5,"n":{"x":90,"y":100},"s":"e"}]').map(function(o){return o.i + ':' + o.s + ':' + o.n.x + ',' + o.n.y}).join('|')"#
        ),
        "1:a:10,20|2:b:30,40|3:c:50,60|4:d:70,80|5:e:90,100"
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('[{"a":1,"b":2,"c":3},{"a":4,"b":5,"c":6},{"a":7,"b":8},{"a":9,"b":10,"c":11,"d":12},{"a":13,"z":14},{"a":15,"b":16,"c":17},{"a":20,"b":19}]'))"#
        ),
        r#"[{"a":1,"b":2,"c":3},{"a":4,"b":5,"c":6},{"a":7,"b":8},{"a":9,"b":10,"c":11,"d":12},{"a":13,"z":14},{"a":15,"b":16,"c":17},{"a":20,"b":19}]"#
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('[{"a":1,"b":2,"c":3},{"a":4,"b":5,"c":6},{"a":7,"\\u0062":8},{"a":9,"a":10,"b":11}]'))"#
        ),
        r#"[{"a":1,"b":2,"c":3},{"a":4,"b":5,"c":6},{"a":7,"b":8},{"a":10,"b":11}]"#
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('[{"k":1,"a":2},{"k":3,"b":4},{"k":5,"a":6},{"k":7,"b":8},{"k":9,"a":10},{"k":11,"b":12}]'))"#
        ),
        r#"[{"k":1,"a":2},{"k":3,"b":4},{"k":5,"a":6},{"k":7,"b":8},{"k":9,"a":10},{"k":11,"b":12}]"#
    );
    assert_eq!(
        eval(
            r#"var a = JSON.parse('[{"2":"a","1":"b","__proto__":{"p":0}},{"2":"c","1":"d","__proto__":{"p":1}},{"2":"f","1":"e","__proto__":{"p":4}}]'); var o = a[2]; [Object.getPrototypeOf(o) === Object.prototype, Object.keys(o).join(','), JSON.stringify(o)].join('|')"#
        ),
        r#"true|1,2,__proto__|{"1":"e","2":"f","__proto__":{"p":4}}"#
    );
    assert_eq!(
        parse_error_message(r#"[{"a":1,"b":2},{"a":3,"b":4},{"a":5,}]"#),
        "Expected double-quoted property name in JSON at position 36 (line 1 column 37)"
    );
    assert_eq!(
        parse_error_message(r#"[{"a":1,"b":2},{"a":3,"b":4},{"a":5,"b" 6}]"#),
        "Expected ':' after property name in JSON at position 40 (line 1 column 41)"
    );
    assert_eq!(
        parse_error_message(r#"[{"a":1,"b":2},{"a":3,"b":4},{"a":5,"b":6 7}]"#),
        "Expected ',' or '}' after property value in JSON at position 42 (line 1 column 43)"
    );
}

#[test]
fn parse_wide_outside_dict_reviver_and_gc_accounting() {
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('[{\"a\":1,\"a\":2},[10,20]]', function(k,v,ctx){ if (ctx && ctx.source) log.push(k+':'+ctx.source); return v; }); log.join(',')"
        ),
        "a:2,0:10,1:20"
    );
    let mut array = String::from("[");
    for i in 0..10 {
        if i > 0 {
            array.push(',');
        }
        array.push_str(&format!("{{\"a\":{i},\"b\":{}}}", i + 1));
    }
    array.push(']');
    let mut wide = String::from("{");
    for i in 0..16 {
        if i > 0 {
            wide.push(',');
        }
        wide.push_str(&format!("\"p{i}\":{i}"));
    }
    wide.push_str(",\"p12\":999}");
    let mut dict = String::from("{");
    for i in 0..70 {
        if i > 0 {
            dict.push(',');
        }
        dict.push_str(&format!("\"q{i}\":{i}"));
    }
    dict.push_str(",\"q65\":777}");
    let json = format!("[{array},{wide},{dict}]");
    let mut wide_expected = String::from("{");
    for i in 0..16 {
        if i > 0 {
            wide_expected.push(',');
        }
        let value = if i == 12 { 999 } else { i };
        wide_expected.push_str(&format!("\"p{i}\":{value}"));
    }
    wide_expected.push('}');
    let mut dict_expected = String::from("{");
    for i in 0..70 {
        if i > 0 {
            dict_expected.push(',');
        }
        let value = if i == 65 { 777 } else { i };
        dict_expected.push_str(&format!("\"q{i}\":{value}"));
    }
    dict_expected.push('}');
    let expected = format!("[{array},{wide_expected},{dict_expected}]");
    let mut engine = crate::Engine::new().expect("engine");
    let source = format!("var s = '{json}'; var r = JSON.parse(s); s === '{json}'");
    assert_eq!(engine.eval_script(&source).expect("parse"), "true");
    assert_eq!(
        engine.eval_script("JSON.stringify(r)").expect("stringify"),
        expected
    );
    assert_eq!(
        engine
            .eval_script(
                "[r[0].length, r[0][9].a, r[0][9].b, r[1].p12, r[2].q65, Object.keys(r[1]).length, Object.keys(r[2]).length].join('|')"
            )
            .expect("values"),
        "10|9|10|999|777|16|70"
    );
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn parse_objects_at_shape_table_cap_use_correct_dictionaries() {
    use crate::atom::Atom;
    use crate::shape::{MAX_TOTAL_SHAPES, PropertyFlags};
    use crate::value::ShapeId;

    let mut engine = crate::Engine::new().expect("engine");
    let mut raw = 1_000_000u32;
    {
        let shapes = &mut engine.realm_mut().vm.heap.shapes;
        while shapes.len() < MAX_TOTAL_SHAPES {
            shapes.transition(ShapeId::EMPTY, Atom(raw), PropertyFlags::DEFAULT);
            raw += 1;
        }
    }
    let before = engine.realm().vm.heap.shapes.len();
    let input = r#"[{"cap!b":1,"cap!a":2,"cap!c":3},{"cap!b":4,"cap!a":5,"cap!c":6},{"cap!b":7,"cap!a":8,"cap!c":9}]"#;
    let source = format!(
        "JSON.stringify(JSON.parse('{input}')) + '|' + \
         Object.keys(JSON.parse('{input}')[0]).join(',') + '|' + \
         JSON.parse('{input}')[1]['cap!a']"
    );
    assert_eq!(
        engine.eval_script(&source).expect("parse at cap"),
        format!("{input}|cap!b,cap!a,cap!c|5")
    );
    let object = engine
        .eval_value("JSON.parse('{\"cap!b\":1,\"cap!a\":2,\"cap!c\":3}')")
        .expect("object");
    let id = object.as_object().expect("object id");
    assert_eq!(engine.realm().vm.heap.shape_of(id), ShapeId::DICT);
    assert_eq!(engine.realm().vm.heap.shapes.len(), before);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn parse_fresh_cached_overflow_and_array_objects_pass_young_gc() {
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"
        globalThis.cached = JSON.parse(
            '[{"a":1,"b":"x","c":[1,2]},{"a":2,"b":"y","c":[3,4]},' +
            '{"a":3,"b":"z","c":[5,6]},{"a":4,"b":"w","c":[]}]');
        globalThis.wide = JSON.parse(
            '{"p1":1,"p2":2,"p3":3,"p4":4,"p5":5,"p6":6,"p7":7,"p8":8,' +
            '"p9":9,"p10":10,"p1":11}');
        globalThis.arrs = JSON.parse(
            '[[],[1,2,3],[1.5,2.5],[1,"s",{"k":true,"n":null}]]');
        globalThis.srcs = [];
        JSON.parse('[10,{"v":20}]', function(k, v, ctx) {
            if (ctx && ctx.source !== undefined) srcs.push(k + "=" + ctx.source);
            return v;
        });
        0
    "#;
    engine.eval_script(setup).expect("setup");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let verify = r#"
        cached.map(o => o.a + o.b + o.c.length).join(',')
        + ' ; ' + [wide.p1, wide.p9, wide.p10, Object.keys(wide).length].join(',')
        + ' ; ' + [arrs[0].length, arrs[1].join('+'), arrs[2].join('+'),
            arrs[3][2].k + ',' + arrs[3][2].n].join(',')
        + ' ; ' + srcs.join('|')
    "#;
    assert_eq!(
        engine.eval_script(verify).expect("verify"),
        "1x2,2y2,3z2,4w0 ; 11,9,10,10 ; 0,1+2+3,1.5+2.5,true,null ; 0=10|v=20"
    );
}

#[test]
fn parse_large_json_shares_repeated_ascii_values_and_preserves_reviver_and_keys() {
    let mut json = String::from("[");
    for i in 0..40 {
        if i > 0 {
            json.push(',');
        }
        json.push_str(
            r#"{"kind":"EventDispatch","url":"https://example.com/resource/app-bundle-main.js","esc":"line\nbreak","uni":"café","one":"x","empty":""}"#,
        );
    }
    json.push(']');
    assert!(json.len() >= 1024);

    let mut heap = Heap::new();
    let mut atoms = AtomTable::new();
    let before = heap.strings.iter_dynamic().count();
    let parsed = json_parse_into_heap(&json, &mut heap, &mut atoms, None, None).expect("json");
    let after = heap.strings.iter_dynamic().count();
    assert!(parsed.is_object());
    // One each for `kind`, `url` and the escaped `esc`, and 40 for `uni`, which is not ASCII.
    assert_eq!(after - before, 43);
    assert!(heap.miscounted().is_empty());

    let script = r#"
        var items = [];
        for (var i = 0; i < 40; i++) {
            items.push('{"k":"EventDispatch","u":"https://example.com/resource/app-bundle-main.js","e":"\\u0045ventDispatch"}');
        }
        var text = '[' + items.join(',') + ']';
        var parsed = JSON.parse(text);
        var map = {};
        for (var j = 0; j < parsed.length; j++) {
            map[parsed[j].k] = (map[parsed[j].k] || 0) + 1;
            map[parsed[j].u] = (map[parsed[j].u] || 0) + 1;
        }
        var sources = [];
        JSON.parse(text, function(k, v, ctx) {
            if (sources.length < 3 && (k === 'k' || k === 'e')) {
                sources.push(k + ':' + ctx.source);
            }
            return v;
        });
        [
            parsed.length,
            parsed[0].k === parsed[39].k,
            parsed[0].u === parsed[39].u,
            parsed[0].k === parsed[0].e,
            map.EventDispatch,
            map['https://example.com/resource/app-bundle-main.js'],
            sources.join('|')
        ].join(',')
    "#;
    assert_eq!(
        eval(script),
        r#"40,true,true,true,40,40,k:"EventDispatch"|e:"\u0045ventDispatch"|k:"EventDispatch""#
    );
}

#[test]
fn parse_persistent_shape_cache_child_hints_mismatches_and_proto() {
    let mut engine = crate::Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                r#"var r1 = JSON.parse('{"a":1,"b":[1,2,3],"c":"text"}'); var r2 = JSON.parse('{"a":4,"b":[5,6],"c":"text"}'); r1.a = 9; [r1.a, r2.a, r2.b.join(','), r1.c === r2.c].join('|')"#
            )
            .expect("warm root"),
        "9|4|5,6|true"
    );
    assert_eq!(
        engine
            .eval_script(
                r#"var n1 = JSON.parse('{"p":{"x":1,"y":2},"q":{"t":"ok"}}'); var n2 = JSON.parse('{"p":{"x":3,"y":4},"q":{"t":"yes"}}'); var n3 = JSON.parse('{"p":{"z":5},"q":{"u":6,"v":7}}'); [n1.p.x, n2.p.y, n2.q.t, n3.p.z, n3.q.v].join('|')"#
            )
            .expect("nested hints"),
        "1|4|yes|5|7"
    );
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify(JSON.parse('{"a":1,"b":2}'))"#)
            .expect("cached"),
        r#"{"a":1,"b":2}"#
    );
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify(JSON.parse('{"a":1}'))"#)
            .expect("prefix"),
        r#"{"a":1}"#
    );
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify(JSON.parse('{"a":1,"b":2,"d":4}'))"#)
            .expect("extra"),
        r#"{"a":1,"b":2,"d":4}"#
    );
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify(JSON.parse('{"a":1,"b":2,"a":9}'))"#)
            .expect("duplicate"),
        r#"{"a":9,"b":2}"#
    );
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify(JSON.parse('{"a" : 1, "b" : 2}'))"#)
            .expect("whitespace"),
        r#"{"a":1,"b":2}"#
    );
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify(JSON.parse('{"a":1,"\\u0062":2}'))"#)
            .expect("escaped"),
        r#"{"a":1,"b":2}"#
    );
    assert_eq!(
        engine
            .eval_script(
                r#"var jp = JSON.parse('{"__proto__":{"x":1}}'); var jp2 = JSON.parse('{"__proto__":{"x":2}}'); var ev = eval('({"__proto__":{"x":3}})'); [Object.getPrototypeOf(jp) === Object.prototype, jp2.__proto__.x, Object.getPrototypeOf(ev) !== Object.prototype, ev.x].join('|')"#
            )
            .expect("proto"),
        "true|2|true|3"
    );
    assert_eq!(
        engine
            .eval_script(
                r#"var warm = JSON.parse('{"k0":1,"k1":2}'); [warm.k0, warm.k1].join('|')"#
            )
            .expect("warm eviction"),
        "1|2"
    );
    let mut items = Vec::new();
    for i in 0..80 {
        items.push(format!("{{\"s{i}\":{i},\"t{i}\":{}}}", i + 1));
    }
    let big = format!("{{\"k0\":[{}],\"k1\":99}}", items.join(","));
    let source = format!(
        "var parsed = JSON.parse('{big}'); [parsed.k0.length, parsed.k0[79].t79, parsed.k1].join('|')"
    );
    assert_eq!(engine.eval_script(&source).expect("eviction"), "80|80|99");
    engine
        .eval_script(r#"var first = JSON.parse('{"c":"text"}'); first.c"#)
        .expect("first short");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(r#"var second = JSON.parse('{"c":"text"}'); second.c === "text""#)
            .expect("second short"),
        "true"
    );
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn json_shortcuts_match_native_and_fall_back_on_edge_cases() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            r#"var t = '{"a":1,"b":[1,2,3],"c":"text"}'; var o = {a:1,b:[1,2,3],c:'text'}; 0"#,
        )
        .expect("warm");
    let loop_script = r#"
        var a = 0;
        var b = 0;
        for (var i = 0; i < 4; i++) {
            a += JSON.parse(t).a;
            b += JSON.stringify(o).length;
        }
        a + '|' + b
    "#;
    if !cfg!(feature = "gc_zeal") {
        let before = crate::counters::total(crate::counters::Event::BuiltinCall);
        assert_eq!(engine.eval_script(loop_script).expect("shortcuts"), "4|120");
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    } else {
        assert_eq!(engine.eval_script(loop_script).expect("shortcuts"), "4|120");
    }
    let fallbacks = r#"
        var out = [];
        function capture(fn) {
            try { return String(fn()); } catch (e) { return e.name; }
        }
        out.push(capture(function() { return JSON.parse(); }));
        out.push(capture(function() { return JSON.parse(123); }));
        out.push(capture(function() {
            return JSON.parse({ toString() { return '{"z":7}'; } }).z;
        }));
        out.push(capture(function() {
            return JSON.parse('{"a":1}', function(k, v) {
                return k === 'a' ? v + 1 : v;
            }).a;
        }));
        out.push(capture(function() { return JSON.parse('{bad'); }));
        out.push(capture(function() { return JSON.stringify(); }));
        out.push(capture(function() { return JSON.stringify(undefined); }));
        out.push(capture(function() { return JSON.stringify(Symbol()); }));
        out.push(capture(function() { return JSON.stringify(() => {}); }));
        out.push(capture(function() {
            return JSON.stringify({ a: 1, b: 2 }, ['b']);
        }));
        out.join('|')
    "#;
    assert_eq!(
        eval(fallbacks),
        concat!(
            "SyntaxError|123|7|2|SyntaxError|undefined|undefined|",
            "undefined|undefined|{\"b\":2}"
        )
    );
    assert_eq!(
        eval(
            r#"
            JSON.parse = function() { return 99; };
            JSON.stringify = function() { return 'custom'; };
            [JSON.parse('{}'), JSON.stringify({})].join('|')
            "#
        ),
        "99|custom"
    );
}

#[test]
fn stringify_deferred_stack_borrowing_ints_strings_and_cycles() {
    let ints = r#"
        JSON.stringify([
            0,1,9,10,99,100,999,1000,9999,10000,2147483647,
            -1,-9,-10,-99,-100,-999,-2147483648,-0,1e400,-1e400,NaN
        ])
    "#;
    assert_eq!(
        eval(ints),
        concat!(
            "[0,1,9,10,99,100,999,1000,9999,10000,2147483647,",
            "-1,-9,-10,-99,-100,-999,-2147483648,0,null,null,null]"
        )
    );
    let objects = r#"
        JSON.stringify({
            a:0,b:9,c:10,d:99,e:100,f:999,g:1000,h:-1,
            i:-2147483648,j:2147483647,k:-0,l:1e400
        })
    "#;
    assert_eq!(
        eval(objects),
        concat!(
            r#"{"a":0,"b":9,"c":10,"d":99,"e":100,"f":999,"g":1000,"h":-1,"#,
            r#""i":-2147483648,"j":2147483647,"k":0,"l":null}"#
        )
    );
    let strings = r#"
        JSON.stringify([
            "", "a", " ", "~", "\"", "\\", "\n", "\r", "\t",
            "\u0000", "\u001f", "\u007f", "\u0080", "caf\u00e9",
            "\ud800", "\udfff", "\ud83d\ude00"
        ])
    "#;
    assert_eq!(
        eval(strings),
        concat!(
            "[\"\",\"a\",\" \",\"~\",\"\\\"\",\"\\\\\",\"\\n\",\"\\r\",\"\\t\",",
            "\"\\u0000\",\"\\u001f\",\"\u{7f}\",\"\u{80}\",\"caf\u{e9}\",",
            "\"\\ud800\",\"\\udfff\",\"\u{1f600}\"]"
        )
    );
    let round_trip = r#"
        var lens = [0,1,7,8,9,14,15,16,32,63,64,65,256,257];
        var ok = true;
        for (var i = 0; i < lens.length; i++) {
            var s = 'a'.repeat(lens[i]);
            if (JSON.parse(JSON.stringify({ k: s })).k !== s) ok = false;
        }
        ok
    "#;
    assert_eq!(eval(round_trip), "true");
    let layout = r#"
        (() => {
            const shared = { x: 1, y: "ok" };
            const root = {
                a: 1, empty: [], nums: [1, 2, 3], mid: shared, b: 42,
                tail: { n: [7, 8], s: "" }
            };
            return JSON.stringify(root);
        })()
    "#;
    assert_eq!(
        eval(layout),
        concat!(
            r#"{"a":1,"empty":[],"nums":[1,2,3],"mid":{"x":1,"y":"ok"},"#,
            r#""b":42,"tail":{"n":[7,8],"s":""}}"#
        )
    );
    let cycles = r#"
        var out = [];
        function capture(fn) {
            try { fn(); return 'no'; } catch (e) { return e.name; }
        }
        var a = { x: 1 }; a.self = a;
        out.push(capture(() => JSON.stringify(a)));
        var b = { x: 1 }; b.self = b; b.y = 2;
        out.push(capture(() => JSON.stringify(b)));
        var c1 = { x: 1 }; var c2 = { y: 2 }; c1.n = c2; c2.back = c1;
        out.push(capture(() => JSON.stringify(c1)));
        var d = { a: [] }; d.a.push(d);
        out.push(capture(() => JSON.stringify(d)));
        out.join('|')
    "#;
    assert_eq!(eval(cycles), "TypeError|TypeError|TypeError|TypeError");
    let depth_guard = r#"
        function wrap(inner, n) {
            var d = inner;
            for (var i = 0; i < n; i++) d = { a: d };
            return d;
        }
        var e = JSON.stringify(wrap({ a: [] }, 511));
        var n = JSON.stringify(wrap({ a: [1, 2, 3] }, 511));
        var ok1 = e.length === 3074 && e.endsWith('{"a":[]}' + '}'.repeat(511));
        var ok2 = n.length === 3079 && n.endsWith('{"a":[1,2,3]}' + '}'.repeat(511));
        function rangeErr(inner) {
            try { JSON.stringify(wrap(inner, 512)); return 'no'; }
            catch (err) { return err.name; }
        }
        [ok1, ok2, rangeErr({ a: [] }), rangeErr({ a: [1, 2, 3] })].join('|')
    "#;
    assert_eq!(eval(depth_guard), "true|true|RangeError|RangeError");
    assert_eq!(
        eval("JSON.stringify({ a: 1, b: { toJSON() { return 99; } } })"),
        r#"{"a":1,"b":99}"#
    );
    let replacer = r#"
        JSON.stringify({ a: 1, b: 2 }, function(k, v) {
            if (k === 'a') this.b = 20;
            return v;
        })
    "#;
    assert_eq!(eval(replacer), r#"{"a":1,"b":20}"#);
    assert_eq!(
        eval("JSON.stringify({ a: 1, b: [1, 2], c: { d: 3 } }, null, 2)"),
        "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2\n  ],\n  \"c\": {\n    \"d\": 3\n  }\n}"
    );
}

#[test]
fn parse_scalar_arrays_key_lengths_duplicates_proto_and_eviction() {
    let scalar_arrays = r#"
        var a = JSON.parse(
            '[[],[1],[1,2],[1,2,3],[1,2,3,4],[1,2,"x"],' +
            '[1,2,3.5],[1,2,-0],[{"a":1},{"a":2}]]');
        [JSON.stringify(a), 1 / a[7][2] === -Infinity].join('|')
    "#;
    assert_eq!(
        eval(scalar_arrays),
        concat!(
            r#"[[],[1],[1,2],[1,2,3],[1,2,3,4],[1,2,"x"],[1,2,3.5],[1,2,0],"#,
            r#"[{"a":1},{"a":2}]]|true"#
        )
    );
    let mut engine = crate::Engine::new().expect("engine");
    let keys = r#"{"a":1,"ab":2,"abcd":3,"abcdef":4,"lineNumber":5,"expressionLocation":6}"#;
    let source = format!(
        "var first = JSON.stringify(JSON.parse('{keys}')); \
         var second = JSON.stringify(JSON.parse('{keys}')); \
         first + '|' + second"
    );
    assert_eq!(
        engine.eval_script(&source).expect("key lengths"),
        format!("{keys}|{keys}")
    );
    assert_eq!(
        eval(r#"JSON.stringify(JSON.parse('{"a":1,"a":2,"b":3}'))"#),
        r#"{"a":2,"b":3}"#
    );
    assert_eq!(
        eval(
            r#"
            var o = JSON.parse('{"__proto__":{"x":1},"a":2}');
            [Object.getPrototypeOf(o) === Object.prototype, o.__proto__.x, o.a,
             JSON.stringify(o)].join('|')
            "#
        ),
        r#"true|1|2|{"__proto__":{"x":1},"a":2}"#
    );
    assert_eq!(
        eval(
            r#"
            var o = JSON.parse('{"b":1,"2":2,"0":3,"10":4,"a":5}');
            [Object.keys(o).join(','), JSON.stringify(o)].join('|')
            "#
        ),
        r#"0,2,10,b,a|{"0":3,"2":2,"10":4,"b":1,"a":5}"#
    );
    let mut engine = crate::Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                r#"
                var warm = JSON.parse('{"k0":1,"k1":2,"k2":3}');
                [warm.k0, warm.k1, warm.k2].join('|')
                "#
            )
            .expect("warm"),
        "1|2|3"
    );
    let mut items = Vec::new();
    for i in 0..80 {
        items.push(format!("{{\"s{i}\":{i},\"t{i}\":{}}}", i + 1));
    }
    let big = format!("{{\"k0\":[{}],\"k1\":99,\"k3\":7}}", items.join(","));
    let source = format!(
        "var parsed = JSON.parse('{big}'); \
         [parsed.k0.length, parsed.k0[79].t79, parsed.k1, parsed.k3, \
         parsed.k2 === undefined].join('|')"
    );
    assert_eq!(
        engine.eval_script(&source).expect("eviction"),
        "80|80|99|7|true"
    );
}

#[test]
fn json_parse_uses_six_slot_class_for_five_and_six_properties() {
    let mut engine = crate::Engine::new().expect("engine");
    let parse = r#"
        globalThis.j5 = JSON.parse('[{"a":100,"b":1,"c":2,"d":3,"e":500},' +
            '{"a":100,"b":1,"c":2,"d":3,"e":500},' +
            '{"a":100,"b":1,"c":2,"d":3,"e":500}]');
        globalThis.j6 = JSON.parse('[{"a":100,"b":1,"c":2,"d":3,"e":500,"f":600},' +
            '{"a":100,"b":1,"c":2,"d":3,"e":500,"f":600},' +
            '{"a":100,"b":1,"c":2,"d":3,"e":500,"f":600}]');
        globalThis.j7 = JSON.parse('[{"a":10,"b":1,"c":2,"d":3,"e":50,"f":60,"g":70},' +
            '{"a":10,"b":1,"c":2,"d":3,"e":50,"f":60,"g":70}]');
        [j5[2].a + j5[2].e, j6[2].a + j6[2].f, j7[1].a + j7[1].g,
            j5[2].f === undefined].join('|')
    "#;
    assert_eq!(engine.eval_script(parse).expect("parse"), "600|700|80|true");
    engine
        .eval_script(
            "globalThis.j5_0 = j5[0]; globalThis.j5_2 = j5[2];
             globalThis.j6_0 = j6[0]; globalThis.j6_2 = j6[2];
             globalThis.j7_0 = j7[0]; globalThis.j7_1 = j7[1]; 0",
        )
        .expect("bind");
    for name in ["j5_0", "j5_2", "j6_0", "j6_2"] {
        let value = engine
            .eval_value(&format!("globalThis.{name}"))
            .expect("object");
        let id = value.as_object().expect("object id");
        let heap = &engine.realm().vm.heap;
        assert_eq!(heap.inline_cap(id), 6, "{name}");
        assert_eq!(heap.outside_room(id), 0, "{name}");
    }
    for name in ["j7_0", "j7_1"] {
        let value = engine
            .eval_value(&format!("globalThis.{name}"))
            .expect("object");
        let id = value.as_object().expect("object id");
        let heap = &engine.realm().vm.heap;
        assert_eq!(heap.inline_cap(id), 8, "{name}");
        assert_eq!(heap.outside_room(id), 0, "{name}");
    }
    engine
        .eval_script("j6_2.g = 700")
        .expect("overflow six slots");
    assert_eq!(
        engine
            .eval_script("j6_2.a + j6_2.f + j6_2.g")
            .expect("overflow sum"),
        "1400"
    );
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("[j5_2.e, j6_2.f, j6_2.g, j7_1.g].join('|')")
            .expect("after gc"),
        "500|600|700|70"
    );
}

fn reference_special(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|&b| b < 0x20 || b == b'"' || b == b'\\' || b >= 0x80)
        .map_or(bytes.len(), |offset| start + offset)
}

#[test]
fn find_json_special_ascii_matches_reference_for_every_byte_and_offset() {
    for value in 0u8..=0xFF {
        for offset in 0..8 {
            let mut buffer = [b'a'; 16];
            buffer[offset] = value;
            for start in 0..=buffer.len() {
                assert_eq!(
                    super::find_json_special_ascii(&buffer, start),
                    reference_special(&buffer, start),
                    "value {value:#04x} offset {offset} start {start}"
                );
            }
        }
    }
}

#[test]
fn find_json_special_ascii_handles_adjacent_boundaries() {
    static CLEAN: [u8; 24] = [b'a'; 24];
    let cases: &[&[u8]] = &[
        &[0x1F, 0x20, b'a', b'a', b'a', b'a', b'a', b'a', b'a'],
        &[b'a', 0x80, 0x1F, b'a', b'a', b'a', b'a', b'a', b'a'],
        &[b'a', b'a', 0x20, 0x21, 0x22, b'a', b'a', b'a', b'a'],
        &[b'a', b'a', b'a', b'a', 0x7F, 0x5C, b'a', b'a', b'a'],
        &[b'a', b'a', b'a', b'a', b'a', b'a', b'a', 0x80, 0x1F],
        &CLEAN,
    ];
    for case in cases {
        for start in 0..=case.len() {
            assert_eq!(
                super::find_json_special_ascii(case, start),
                reference_special(case, start),
                "case {case:?} start {start}"
            );
        }
    }
}

#[test]
fn swar_string_scan_and_escape_round_trip() {
    let long = "abcdefghijklmnopqrstuvwxyz0123456789".repeat(8);
    let json = format!(
        "{{\"long\":\"{long}\",\"esc\":\"a\\n\\t\\\"b\\\\c\\u0001\\u001f\",\"utf\":\"héllo 🌍\"}}"
    );
    let script = format!(
        "var o=JSON.parse({json:?}); var s=JSON.stringify(o); [o.long.length, o.esc.length, o.utf === 'héllo 🌍', s === {json:?}].join('|')"
    );
    assert_eq!(eval(&script), "288|9|true|true");
}

#[test]
fn reviver_sources_and_shared_stringify_stay_correct() {
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('{\"a\":1,\"a\":2}', function(k,v,c){ log.push(k+':'+String(c && c.source)); return v }); log.join(',')"
        ),
        "a:2,:undefined"
    );
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('42', function(k,v,c){ log.push((k||'root')+':'+c.source); return v }); log.join(',')"
        ),
        "root:42"
    );
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('{\"a\":1}', function(k,v,c){ log.push((k||'root')+':'+String(c && c.source)); return v }); log.join(',')"
        ),
        "a:1,root:undefined"
    );
    assert_eq!(
        eval(
            "var shared={x:1}; var a=[]; for(var i=0;i<100;i++) a.push(shared); JSON.stringify(a).length"
        ),
        "801"
    );
    assert_eq!(
        crate::eval_fresh("var o={}; o.self=o; JSON.stringify(o)")
            .expect_err("cycle")
            .kind,
        crate::error::ErrorKind::TypeError
    );
}

fn eval_error_kind(source: &str) -> crate::error::ErrorKind {
    crate::eval_fresh(source).expect_err(source).kind
}

#[test]
fn reviver_order_mutations_deletes_and_freeze() {
    assert_eq!(
        eval(
            r#"var log = []; JSON.parse('{"b":1,"2":2,"0":3,"a":[10,20]}', function(k, v) { log.push(k + ':' + typeof v + ':' + (this[k] === v)); return v; }); log.join(',')"#
        ),
        "0:number:true,2:number:true,b:number:true,0:number:true,1:number:true,a:object:true,:object:true"
    );
    assert_eq!(
        eval(
            r#"var r = []; var o = JSON.parse('{"a":1,"b":2,"c":3}', function(k, v) { r.push(k); if (k === 'a') { delete this.b; this.d = 4; } if (k === 'c') this.c = 99; return v; }); r.join(',') + '|' + JSON.stringify(o)"#
        ),
        r#"a,b,c,|{"a":1,"c":3,"d":4}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":1,"b":2}', function(k, v) { if (k === 'a') this.b = { x: 5 }; return k === 'x' ? v * 2 : v; }); JSON.stringify(o)"#
        ),
        r#"{"a":1,"b":{"x":10}}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":1,"b":2}', function(k, v) { if (k === 'a') delete this.a; return v; }); JSON.stringify(o)"#
        ),
        r#"{"b":2,"a":1}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":1}', function(k, v) { if (k === 'a') Object.freeze(this); return k === 'a' ? 99 : v; }); JSON.stringify(o)"#
        ),
        r#"{"a":1}"#
    );
    assert_eq!(
        eval(
            r#"var a = JSON.parse('[1,2,3]', (k, v) => k === '1' ? undefined : v); [(1 in a), a.length, JSON.stringify(a)].join('|')"#
        ),
        "false|3|[1,null,3]"
    );
    assert_eq!(
        eval(
            r#"var a = JSON.parse('[1,2,3]', function(k, v) { if (k === '0') this.length = 1; return k === '1' ? 9 : v; }); a.length + ':' + JSON.stringify(a)"#
        ),
        "2:[1,9]"
    );
    assert_eq!(
        eval(r#"JSON.stringify(JSON.parse('{"a":1,"b":[2,3]}', () => 7))"#),
        "7"
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":1,"b":[2,3]}', (k) => k === '' ? { done: true } : k))"#
        ),
        r#"{"done":true}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":1,"b":2}', function(k, v) { if (k === 'a') Object.defineProperty(this, 'b', { get() { return 42; }, enumerable: true, configurable: true }); return v; }); JSON.stringify(o)"#
        ),
        r#"{"a":1,"b":42}"#
    );
    assert_eq!(
        eval_error_kind(
            r#"JSON.parse('{"a":1,"b":2}', function(k, v) { if (k === 'a') this.b = this; return v; })"#
        ),
        crate::error::ErrorKind::RangeError
    );
    assert_eq!(
        eval(
            r#"var msg = ''; try { JSON.parse('{"a":1,"b":2}', (k, v) => { if (k === 'a') throw new Error('stop'); return v; }); } catch (e) { msg = e.message; } msg + '|' + JSON.stringify(JSON.parse('{"x":3}', (k, v) => v))"#
        ),
        r#"stop|{"x":3}"#
    );
}

#[test]
fn reviver_nested_interleaved_and_context() {
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":"{\\"x\\":1}","b":2}', function(k, v) { if (k === 'a') return JSON.parse(v, (k2, v2) => typeof v2 === 'number' ? v2 + 10 : v2); return v; }); JSON.stringify(o)"#
        ),
        r#"{"a":{"x":11},"b":2}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":[3,1,2],"s":"ab"}', (k, v) => k === 'a' ? v.sort((x, y) => x - y) : k === 's' ? v.replace(/[a-z]/g, (m) => m.toUpperCase()) : v); JSON.stringify(o)"#
        ),
        r#"{"a":[1,2,3],"s":"AB"}"#
    );
    assert_eq!(
        eval(
            r#"var a = ['{"v":2}', '{"v":1}'].sort((x, y) => JSON.parse(x, (k, v) => v).v - JSON.parse(y, (k, v) => v).v); a.join('|')"#
        ),
        r#"{"v":1}|{"v":2}"#
    );
    assert_eq!(
        eval(
            r#"var log = []; JSON.parse('{"a":1,"b":2}', function(k, v, ctx) { log.push(k + ':' + (ctx && ctx.source)); return v; }); log.join('|')"#
        ),
        "a:1|b:2|:undefined"
    );
    assert_eq!(
        eval(
            r#"var log = []; JSON.parse('{"a":1.0}', function() { log.push(arguments[0] + ':' + arguments[2].source); return arguments[1]; }); log.join('|')"#
        ),
        "a:1.0|:undefined"
    );
    assert_eq!(
        eval(
            r#"var fn = function(k, v) { return typeof v === 'number' ? v + this.add : v; }.bind({ add: 5 }); JSON.stringify(JSON.parse('{"a":1}', fn))"#
        ),
        r#"{"a":6}"#
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":1,"b":{"c":2}}', (k, v) => k === 'c' ? undefined : v))"#
        ),
        r#"{"a":1,"b":{}}"#
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":1}', function(k, v) { if (k === 'a') Object.defineProperty(this, 'b', { value: v * 2, enumerable: true }); return v; }))"#
        ),
        r#"{"a":1,"b":2}"#
    );
    assert_eq!(
        eval(
            r#"var a = JSON.parse('[1,2]', function(k, v) { if (k === '0') this[5] = 9; return v; }); [a.length, JSON.stringify(a)].join('|')"#
        ),
        "6|[1,2,null,null,null,9]"
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":1}', new Proxy((k, v) => typeof v === 'number' ? v * 2 : v, {})))"#,
        ),
        r#"{"a":2}"#
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":{"b":1}}', function(k, v) { if (k === 'b') Object.setPrototypeOf(this, null); return v; }))"#
        ),
        r#"{"a":{"b":1}}"#
    );
}

#[test]
fn parse_reviver_arities_match_for_deep_and_empty_text() {
    let script = r#"
        function run(s) {
            var plain = JSON.stringify(JSON.parse(s));
            var oneLog = [];
            var one = JSON.stringify(JSON.parse(s, function(k) {
                oneLog.push(k + ':' + (arguments[2] && arguments[2].source));
                return arguments[1];
            }));
            var two = JSON.stringify(JSON.parse(s, function(k, v) { return v; }));
            var log = [];
            var three = JSON.stringify(JSON.parse(s, function(k, v, ctx) {
                log.push(k + ':' + (ctx && ctx.source));
                return v;
            }));
            return [plain, one, two, three,
                oneLog.join('|') === log.join('|'), log.join('|')].join(' ; ');
        }
        run('{"a":{"b":[1,"x",{"c":null}]}}') + ' # ' + run('""')
    "#;
    assert_eq!(
        eval(script),
        r#"{"a":{"b":[1,"x",{"c":null}]}} ; {"a":{"b":[1,"x",{"c":null}]}} ; {"a":{"b":[1,"x",{"c":null}]}} ; {"a":{"b":[1,"x",{"c":null}]}} ; true ; 0:1|1:"x"|c:null|2:undefined|b:undefined|a:undefined|:undefined # "" ; "" ; "" ; "" ; true ; :"""#
    );
}
