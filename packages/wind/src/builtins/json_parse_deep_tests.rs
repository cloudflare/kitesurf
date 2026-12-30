// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use crate::atom::AtomTable;
use crate::builtins::json_codec::json_parse_into_heap;
use crate::builtins::json_errors::{fault, unexpected_token};
use crate::error::ErrorKind;
use crate::heap::Heap;
use crate::value::Value;

struct Fixture {
    heap: Heap,
    atoms: AtomTable,
}

fn fixture() -> Fixture {
    Fixture {
        heap: Heap::new(),
        atoms: AtomTable::new(),
    }
}

fn js_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn assert_vm_clean(engine: &crate::Engine) {
    let vm = &engine.realm().vm;
    assert_eq!(vm.native_depth, 0);
    assert_eq!(vm.stack_weight, 0);
    assert!(vm.frames.is_empty());
}

#[test]
fn parses_deep_containers_past_512() {
    let big = if cfg!(feature = "gc_zeal") || cfg!(miri) {
        560
    } else {
        10_000
    };
    let mut engine = crate::Engine::new().expect("engine");
    for depth in [512usize, 513, 560, big] {
        let arrays = format!(
            "var v = JSON.parse('['.repeat({depth}) + '42' + ']'.repeat({depth})); \
             var n = 0; while (Array.isArray(v)) {{ n++; v = v[0]; }} n + ':' + v"
        );
        assert_eq!(
            engine.eval_script(&arrays).expect("nested arrays"),
            format!("{depth}:42")
        );
        let objects = format!(
            "var v = JSON.parse('{{\"a\":'.repeat({depth}) + '42' + '}}'.repeat({depth})); \
             var n = 0; while (v !== null && typeof v === 'object' && !Array.isArray(v)) \
             {{ n++; v = v.a; }} n + ':' + v"
        );
        assert_eq!(
            engine.eval_script(&objects).expect("nested objects"),
            format!("{depth}:42")
        );
        let alternating = format!(
            "var v = JSON.parse('[{{\"a\":'.repeat({depth}) + '42' + '}}]'.repeat({depth})); \
             var n = 0; while (v !== null && typeof v === 'object') \
             {{ v = Array.isArray(v) ? v[0] : v.a; n++; }} n + ':' + v"
        );
        assert_eq!(
            engine.eval_script(&alternating).expect("alternating"),
            format!("{}:42", depth * 2)
        );
        let outer = depth - 1;
        for (leaf, check) in [
            (
                "{}",
                "v !== null && typeof v === 'object' && !Array.isArray(v) \
                 && Object.keys(v).length === 0",
            ),
            ("[]", "Array.isArray(v) && v.length === 0"),
        ] {
            let empty = format!(
                "var v = JSON.parse('['.repeat({outer}) + '{leaf}' + ']'.repeat({outer})); \
                 for (var i = 0; i < {outer}; i++) v = v[0]; ({check}) ? 'ok' : 'bad'"
            );
            assert_eq!(
                engine.eval_script(&empty).expect("empty leaf"),
                "ok",
                "depth {depth} leaf {leaf}"
            );
        }
    }
    let siblings = "var v = JSON.parse('[' + '['.repeat(540) + '42' + ']'.repeat(540) \
                    + ',' + '['.repeat(540) + '42' + ']'.repeat(540) + ']'); \
                    var a = v[0], b = v[1], na = 0, nb = 0; \
                    while (Array.isArray(a)) { na++; a = a[0]; } \
                    while (Array.isArray(b)) { nb++; b = b[0]; } \
                    na + ':' + a + ':' + nb + ':' + b";
    assert_eq!(
        engine.eval_script(siblings).expect("sibling deep subtrees"),
        "540:42:540:42"
    );
}

#[test]
fn deep_parse_matches_shallow_semantics() {
    let mut engine = crate::Engine::new().expect("engine");
    let helper = r#"
        var same = function(a, b) {
            if (typeof a !== typeof b) return false;
            if (a === null || b === null) return a === b;
            if (typeof a !== 'object') return Object.is(a, b);
            if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
            if (Array.isArray(a) !== Array.isArray(b)) return false;
            var ka = Reflect.ownKeys(a), kb = Reflect.ownKeys(b);
            if (ka.length !== kb.length) return false;
            for (var i = 0; i < ka.length; i++) {
                if (ka[i] !== kb[i]) return false;
                var da = Object.getOwnPropertyDescriptor(a, ka[i]);
                var db = Object.getOwnPropertyDescriptor(b, kb[i]);
                if (da.writable !== db.writable || da.enumerable !== db.enumerable ||
                    da.configurable !== db.configurable) return false;
                if (!same(da.value, db.value)) return false;
            }
            return true;
        };
        function deepEqual(inner) {
            var wrapped = JSON.parse('{"w":'.repeat(520) + inner + '}'.repeat(520));
            var deep = wrapped;
            for (var i = 0; i < 520; i++) deep = deep.w;
            return same(deep, JSON.parse(inner));
        }
    "#;
    engine.eval_script(helper).expect("helper");
    let mut wide = String::from("{");
    for i in 0..80 {
        if i > 0 {
            wide.push(',');
        }
        wide.push_str(&format!("\"p{i}\":{i}"));
    }
    wide.push('}');
    let inputs = [
        String::from(r#"{"a":1,"a":2}"#),
        String::from(r#"{"__proto__":{"x":1}}"#),
        String::from("-0"),
        String::from("[1.5,-2.25e3,1e400,0.0001,9007199254740993]"),
        String::from(
            r#"{"s":"caf\u00e9","e":"\u0041\n\t\"\\\/","lone":"\ud800","pair":"\ud83d\ude00"}"#,
        ),
        wide,
        String::from("[1,2,3,4,5]"),
        String::from(r#"[1,"x",null,true,2.5,{"k":1}]"#),
    ];
    for inner in &inputs {
        let script = format!("deepEqual({}) ? 'ok' : 'bad'", js_string(inner));
        assert_eq!(
            engine.eval_script(&script).expect("deepEqual"),
            "ok",
            "{inner}"
        );
    }
    let eval_literal = r#"
        var inner = '{"__proto__":{"x":1}}';
        var lit = '['.repeat(520) + inner + ']'.repeat(520);
        var deep = eval('(' + lit + ')');
        for (var i = 0; i < 520; i++) deep = deep[0];
        var shallow = eval('(' + inner + ')');
        [deep.x, Object.getPrototypeOf(deep) !== Object.prototype,
         Object.getPrototypeOf(deep).x, Object.keys(deep).join(','),
         Object.keys(shallow).join(','),
         Object.getPrototypeOf(shallow) !== Object.prototype,
         Object.getPrototypeOf(shallow).x].join('|')
    "#;
    assert_eq!(
        engine.eval_script(eval_literal).expect("eval literal"),
        "1|true|1|||true|1"
    );
}

#[test]
fn deep_parse_error_messages_and_cleanup() {
    let mut f = fixture();
    f.heap.roots.push(Value::NULL);
    let before_roots = f.heap.roots.len();
    let cases: &[(&str, usize, Option<&str>)] = &[
        ("[1,]", 3, None),
        (
            "{\"a\":1,}",
            7,
            Some("Expected double-quoted property name"),
        ),
        ("{\"a\" 1}", 5, Some("Expected ':' after property name")),
        ("{1:2}", 1, Some("Expected property name or '}'")),
        ("[,]", 1, None),
        ("{,}", 1, Some("Expected property name or '}'")),
        (
            "{\"a\":1 \"b\":2}",
            7,
            Some("Expected ',' or '}' after property value"),
        ),
        ("[1 2]", 3, Some("Expected ',' or ']' after array element")),
        ("\"\\x41\"", 2, Some("Bad escaped character")),
        ("01", 1, Some("Unexpected number")),
    ];
    for &(bad, at_in_bad, what) in cases {
        for (open, close) in [
            ("[".repeat(530), "]".repeat(530)),
            ("[\n".repeat(530), "\n]".repeat(530)),
        ] {
            let input = format!("{open}{bad}{close}");
            let at = open.len() + at_in_bad;
            let expected = match what {
                Some(what) => fault(&input, what, at),
                None => unexpected_token(&input, at),
            };
            let error = json_parse_into_heap(&input, &mut f.heap, &mut f.atoms, None, None)
                .expect_err("bad json");
            assert_eq!(error.kind, ErrorKind::SyntaxError, "{bad}");
            assert_eq!(error.message.as_str(), expected.message.as_str(), "{bad}");
            assert_eq!(f.heap.roots.len(), before_roots, "{bad}");
        }
    }
    let unclosed = "[".repeat(540);
    for (open, close) in [
        ("[".repeat(530), "]".repeat(530)),
        ("[\n".repeat(530), "\n]".repeat(530)),
    ] {
        let input = format!("{open}{unclosed}{close}");
        let expected = fault(
            &input,
            "Expected ',' or ']' after array element",
            input.len(),
        );
        let error = json_parse_into_heap(&input, &mut f.heap, &mut f.atoms, None, None)
            .expect_err("unclosed arrays");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        assert_eq!(error.message.as_str(), expected.message.as_str());
        assert_eq!(f.heap.roots.len(), before_roots);
        let objects = format!("{open}{}{close}", "{".repeat(540));
        let at = open.len() + 1;
        let expected = fault(&objects, "Expected property name or '}'", at);
        let error = json_parse_into_heap(&objects, &mut f.heap, &mut f.atoms, None, None)
            .expect_err("unclosed objects");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        assert_eq!(error.message.as_str(), expected.message.as_str());
        assert_eq!(f.heap.roots.len(), before_roots);
    }
    for input in ["[".repeat(540), "{\"a\":".repeat(540)] {
        let error = json_parse_into_heap(&input, &mut f.heap, &mut f.atoms, None, None)
            .expect_err("bare unterminated");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        assert_eq!(error.message.as_str(), "Unexpected end of JSON input");
        assert_eq!(f.heap.roots.len(), before_roots);
    }
}

#[test]
fn deep_parse_reviver_parses_then_hits_guard() {
    let deep_depths: &[usize] = if cfg!(feature = "gc_zeal") || cfg!(miri) {
        &[600]
    } else {
        &[600, 2000]
    };
    for &depth in deep_depths {
        for make in [
            "function(k, v) { return v; }",
            "function(k, v, ctx) { return v; }",
        ] {
            let mut engine = crate::Engine::new().expect("engine");
            let script =
                format!("JSON.parse('['.repeat({depth}) + '1' + ']'.repeat({depth}), {make})");
            let error = engine.eval_script(&script).expect_err("deep reviver");
            assert_eq!(error.kind, ErrorKind::RangeError, "depth {depth}");
            assert_eq!(error.message.as_str(), "Maximum call stack size exceeded");
            assert_vm_clean(&engine);
        }
    }
    for make in [
        "function(k, v) { return v; }",
        "function(k, v, ctx) { return v; }",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        let script = format!("JSON.parse('['.repeat(600) + '[1,]' + ']'.repeat(600), {make})");
        let error = engine.eval_script(&script).expect_err("bad deep json");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        assert_vm_clean(&engine);
    }
    let mut shallow = crate::Engine::new().expect("engine");
    let two_arg = "var v = JSON.parse('['.repeat(200) + '1' + ']'.repeat(200), \
                    function(k, v) { return typeof v === 'number' ? v + 1 : v; }); \
                    var d = 0; while (Array.isArray(v)) { d++; v = v[0]; } d + ':' + v";
    assert_eq!(
        shallow.eval_script(two_arg).expect("shallow 2-arg"),
        "200:2"
    );
    let leaf = r#"{"a":1.00,"b":-0,"c":"hi","arr":[1.00,-0,"hi"]}"#;
    let three_arg = format!(
        "var bad = 0, prims = []; \
         JSON.parse('['.repeat(200) + {} + ']'.repeat(200), function(k, v, ctx) {{ \
           if (v !== null && typeof v === 'object') {{ \
             if (ctx.source !== undefined) bad++; \
           }} else if (k === 'a' || k === 'b' || k === 'c' || k === '0' || k === '1' \
             || k === '2') {{ \
             prims.push(k + ':' + ctx.source); \
           }} \
           return v; \
         }}); \
         bad + '|' + prims.join('|')",
        js_string(leaf)
    );
    assert_eq!(
        shallow.eval_script(&three_arg).expect("shallow 3-arg"),
        r#"0|a:1.00|b:-0|c:"hi"|0:1.00|1:-0|2:"hi""#
    );
    let mut cycle = crate::Engine::new().expect("engine");
    let error = cycle
        .eval_script(
            "JSON.parse('{\"a\":1,\"self\":2}', \
             function(k, v) { if (k === 'a') this.self = this; return v; })",
        )
        .expect_err("reviver cycle");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message.as_str(), "Maximum call stack size exceeded");
    assert_vm_clean(&cycle);
}

#[test]
fn deep_parse_gc_zeal_roots_open_containers() {
    let depth = if cfg!(feature = "gc_zeal") || cfg!(miri) {
        520
    } else {
        540
    };
    let mut json = String::new();
    for i in 0..depth {
        if i % 2 == 0 {
            json.push_str("{\"s\":\"long_heap_string_value\",\"b\":[1,2],\"n\":");
        } else {
            json.push_str("[\"long_heap_string_value\",{\"k\":1},");
        }
    }
    json.push_str("{\"leaf\":\"done\"}");
    for i in (0..depth).rev() {
        json.push(if i % 2 == 0 { '}' } else { ']' });
    }
    let script = format!(
        "var v = JSON.parse({}); var d = 0, ok = true; \
         while (!(v !== null && typeof v === 'object' && !Array.isArray(v) \
             && v.leaf === 'done')) {{ \
           if (Array.isArray(v)) {{ \
             if (v.length !== 3 || v[0] !== 'long_heap_string_value' || \
                 v[1] === null || typeof v[1] !== 'object' || v[1].k !== 1) ok = false; \
             v = v[2]; \
           }} else {{ \
             if (v.s !== 'long_heap_string_value' || !Array.isArray(v.b) || \
                 v.b.length !== 2 || v.b[0] !== 1 || v.b[1] !== 2) ok = false; \
             v = v.n; \
           }} \
           d++; \
         }} \
         ok && d === {depth} && v.leaf === 'done' ? 'ok' : d + ':' + ok",
        js_string(&json)
    );
    let mut engine = crate::Engine::new().expect("engine");
    assert_eq!(engine.eval_script(&script).expect("gc zeal roots"), "ok");
}
