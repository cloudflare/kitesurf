// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn eval_err(source: &str) -> ErrorKind {
    crate::eval_fresh(source).expect_err(source).kind
}

#[test]
fn parses_and_serializes_boa_json_payloads() {
    let payload = r#"{"a":[1,2.5,null,true,false,"x"],"b":{"c":"\u0041"}}"#;
    let source = format!("JSON.stringify(JSON.parse('{payload}'))");
    assert_eq!(
        eval(&source),
        r#"{"a":[1,2.5,null,true,false,"x"],"b":{"c":"A"}}"#
    );
    assert_eq!(eval("JSON.parse(' -0 ')"), "0");
    assert_eq!(eval("1 / JSON.parse('-0')"), "-Infinity");
    assert_eq!(
        eval("JSON.stringify(JSON.parse('{\"x\":1e400}'))"),
        r#"{"x":null}"#
    );
    assert_eq!(eval("JSON.parse('9007199254740993')"), "9007199254740992");
    assert_eq!(
        eval("JSON.stringify(JSON.parse('\"\\\\u0001\\\\\"\\\\\\\\\\\\/\"'))"),
        "\"\\u0001\\\"\\\\/\""
    );
    assert_eq!(eval("JSON.parse('\"\\\\ud83d\\\\ude00\"')"), "\u{1f600}");
    assert_eq!(
        eval("JSON.stringify({a:undefined,b:function(){},c:1})"),
        r#"{"c":1}"#
    );
    assert_eq!(
        eval("JSON.stringify([undefined,function(){},1])"),
        "[null,null,1]"
    );
    assert_eq!(eval("JSON.stringify(undefined)"), "undefined");
    assert_eq!(eval("JSON.stringify(function(){})"), "undefined");
    assert_eq!(eval("JSON.stringify({a:1,b:2})"), r#"{"a":1,"b":2}"#);
}
#[test]
fn reviver_walks_objects_arrays_and_deletes() {
    assert_eq!(
        eval("JSON.parse('{\"a\":1,\"b\":2}', function(k, v){ return k === 'a' ? v + 10 : v; }).a"),
        "11"
    );
    assert_eq!(
        eval(
            "var o = JSON.parse('{\"a\":1,\"b\":2}', function(k, v){ return k === 'b' ? undefined : v; }); JSON.stringify(o)"
        ),
        r#"{"a":1}"#
    );
    assert_eq!(
        eval(
            "JSON.stringify(JSON.parse('[1,2,3]', function(k, v){ return k === '1' ? undefined : v; }))"
        ),
        "[1,null,3]"
    );
    assert_eq!(
        eval(
            "JSON.parse('{\"a\":{\"b\":1}}', function(k, v){ return typeof v === 'number' ? v * 2 : v; }).a.b"
        ),
        "2"
    );
    assert_eq!(
        eval(
            "JSON.parse('1', function(k, v){ return k === '' && typeof v === 'number' ? v + 1 : v; })"
        ),
        "2"
    );
}

#[test]
fn replacer_and_space_apply_spec_rules() {
    assert_eq!(
        eval(
            "JSON.stringify({a:1,b:2}, function(k, v){ return typeof v === 'number' ? v * 2 : v; })"
        ),
        r#"{"a":2,"b":4}"#
    );
    assert_eq!(
        eval("JSON.stringify({a:1,b:2}, function(k, v){ return k === 'b' ? undefined : v; })"),
        r#"{"a":1}"#
    );
    assert_eq!(
        eval("JSON.stringify({a:1,b:2,c:3}, ['c', 'a', 1, 'c'])"),
        r#"{"c":3,"a":1}"#
    );
    assert_eq!(
        eval("JSON.stringify({1:9, a:1}, ['a', 1, '1', 'a'])"),
        r#"{"a":1,"1":9}"#
    );
    assert_eq!(eval("JSON.stringify({a:1,b:2}, {})"), r#"{"a":1,"b":2}"#);
    assert_eq!(eval("JSON.stringify({a:1}, null, 2)"), "{\n  \"a\": 1\n}");
    assert_eq!(
        eval("JSON.stringify([1,2], null, 4)"),
        "[\n    1,\n    2\n]"
    );
    assert_eq!(
        eval("JSON.stringify({a:1}, null, '--')"),
        "{\n--\"a\": 1\n}"
    );
    assert_eq!(
        eval("JSON.stringify({a:1}, null, 12)"),
        "{\n          \"a\": 1\n}"
    );
    assert_eq!(eval("JSON.stringify({a:1}, null, 0)"), r#"{"a":1}"#);
    assert_eq!(
        eval("JSON.stringify({a:1}, null, '123456789012345')"),
        "{\n1234567890\"a\": 1\n}"
    );
}
#[test]
fn to_json_raw_json_and_errors() {
    assert_eq!(
        eval("JSON.stringify({a:{toJSON:function(k){ return k; }}})"),
        r#"{"a":"a"}"#
    );
    assert_eq!(
        eval(
            "BigInt.prototype.toJSON=function(){return this===1n?'prim':'boxed'}; JSON.stringify(Object(1n))"
        ),
        "\"boxed\""
    );
    assert_eq!(
        eval("JSON.stringify(new Date(0))"),
        "\"1970-01-01T00:00:00.000Z\""
    );
    assert_eq!(
        eval("JSON.stringify({d:new Date(0)})"),
        r#"{"d":"1970-01-01T00:00:00.000Z"}"#
    );
    assert_eq!(
        eval("JSON.stringify({a:JSON.rawJSON('123')})"),
        r#"{"a":123}"#
    );
    assert_eq!(eval("JSON.stringify(JSON.rawJSON('\"hi\"'))"), "\"hi\"");
    assert_eq!(eval("JSON.isRawJSON(JSON.rawJSON('1'))"), "true");
    assert_eq!(eval("JSON.isRawJSON({})"), "false");
    assert_eq!(eval("JSON.isRawJSON(1)"), "false");
    assert_eq!(eval_err("JSON.rawJSON('[1]')"), ErrorKind::SyntaxError);
    assert_eq!(eval_err("JSON.rawJSON(' 1')"), ErrorKind::SyntaxError);
    assert_eq!(eval_err("JSON.rawJSON('')"), ErrorKind::SyntaxError);
    assert_eq!(eval("JSON.stringify(JSON.rawJSON(1))"), "1");
    assert_eq!(eval_err("JSON.rawJSON(Symbol())"), ErrorKind::TypeError);
    assert_eq!(eval_err("JSON.parse('{')"), ErrorKind::SyntaxError);
    assert_eq!(eval_err("JSON.parse('[1,]')"), ErrorKind::SyntaxError);
    assert_eq!(eval_err("JSON.parse('01')"), ErrorKind::SyntaxError);
    assert_eq!(
        eval_err("var o = {}; o.self = o; JSON.stringify(o)"),
        ErrorKind::TypeError
    );
    assert_eq!(eval_err("JSON.stringify(BigInt(5))"), ErrorKind::TypeError);
    assert_eq!(
        eval_err("JSON.stringify({a:BigInt(5)})"),
        ErrorKind::TypeError
    );
    assert_eq!(
        eval_err("var a = []; a.push(a); JSON.stringify(a)"),
        ErrorKind::TypeError
    );
}

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use std::println;

use crate::atom::AtomTable;
use crate::builtins::json_codec::{MAX_JSON_DEPTH, json_parse_into_heap, json_stringify_value};
use crate::heap::{ElementsKind, Heap, ObjHeader, SparseElements};
use crate::shape::MAX_SHAPE_PROPS;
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
fn parse(f: &mut Fixture, input: &str) -> Value {
    let value = json_parse_into_heap(input, &mut f.heap, &mut f.atoms, None, None).expect("json");
    f.heap.roots.push(value);
    value
}
fn stringify(f: &Fixture, value: Value, space: Option<&str>) -> Option<String> {
    json_stringify_value(value, &f.heap, &f.atoms, space).expect("stringify")
}

#[test]
fn parses_primitives_numbers_and_strings() {
    let mut f = fixture();
    assert_eq!(parse(&mut f, "null"), Value::NULL);
    assert_eq!(parse(&mut f, "true"), Value::TRUE);
    assert_eq!(parse(&mut f, "false"), Value::FALSE);
    assert_eq!(parse(&mut f, "18"), Value::from_i32(18));
    assert_eq!(parse(&mut f, "-2147483648"), Value::from_i32(i32::MIN));
    let zero = parse(&mut f, "-0");
    assert!(zero.is_f64() && zero.as_f64_unchecked().to_bits() == (-0.0f64).to_bits());
    assert!(parse(&mut f, "1e400").as_f64_unchecked().is_infinite());
    assert_eq!(parse(&mut f, "1.5"), Value::from_f64(1.5));
    assert_eq!(
        parse(&mut f, "9007199254740993").as_f64_unchecked(),
        9007199254740992.0
    );
    let hello = parse(&mut f, "\"hello\"");
    assert_eq!(stringify(&f, hello, None).as_deref(), Some("\"hello\""));
    let latin1 = parse(&mut f, "\"caf\u{00e9}\"");
    let id = latin1.as_string().expect("string");
    assert!(
        !f.heap.strings.is_utf16(id)
            && f.heap.strings.as_latin1(id) == Some(&[0x63, 0x61, 0x66, 0xE9][..])
    );
    let escaped = parse(&mut f, r#""a\"b\\c\/d\b\f\n\r\t\u0041""#);
    assert_eq!(
        stringify(&f, escaped, None).as_deref(),
        Some(r#""a\"b\\c/d\b\f\n\r\tA""#)
    );
    let lone = parse(&mut f, r#""\ud800""#);
    assert_eq!(stringify(&f, lone, None).as_deref(), Some(r#""\ud800""#));
    let pair = parse(&mut f, r#""\ud83d\ude00""#);
    assert_eq!(stringify(&f, pair, None).as_deref(), Some("\"\u{1f600}\""));
}
#[test]
fn objects_and_arrays_use_heap_layouts() {
    let mut f = fixture();
    let proto_obj = f
        .heap
        .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
    f.heap.roots.push(Value::from_object(proto_obj));
    let value = json_parse_into_heap(
        "{\"a\":1,\"b\":[2,3]}",
        &mut f.heap,
        &mut f.atoms,
        Some(proto_obj),
        None,
    )
    .expect("object");
    let id = value.as_object().expect("object");
    assert_eq!(f.heap.proto_of(id), Some(proto_obj));
    assert_eq!(f.heap.inline_cap(id), 2);
    let atom = f.atoms.intern("a");
    let slot = f.heap.shapes.lookup(f.heap.shape_of(id), atom).expect("a");
    assert_eq!(
        f.heap.get_inline(id, slot.offset as u8),
        Some(Value::from_i32(1))
    );
    assert_eq!(
        stringify(&f, value, None).as_deref(),
        Some("{\"a\":1,\"b\":[2,3]}")
    );
    let duplicate = parse(&mut f, "{\"a\":1,\"a\":2}");
    assert_eq!(stringify(&f, duplicate, None).as_deref(), Some("{\"a\":2}"));
    let mut wide = String::from("{");
    for index in 0..12 {
        if index > 0 {
            wide.push(',');
        }
        wide.push_str(&format!("\"k{index}\":{index}"));
    }
    wide.push('}');
    let object = parse(&mut f, &wide);
    assert_eq!(f.heap.inline_cap(object.as_object().expect("object")), 8);
    assert_eq!(stringify(&f, object, None).as_deref(), Some(wide.as_str()));
    let mut huge = String::from("{");
    for index in 0..70 {
        if index > 0 {
            huge.push(',');
        }
        huge.push_str(&format!("\"p{index}\":{index}"));
    }
    huge.push('}');
    let dict = parse(&mut f, &huge);
    assert_eq!(
        f.heap.shape_of(dict.as_object().expect("object")),
        ShapeId::DICT
    );
    assert_eq!(stringify(&f, dict, None).as_deref(), Some(huge.as_str()));
    let ints = parse(&mut f, "[1,2,3]");
    let floats = parse(&mut f, "[1,2.5,-0]");
    let mixed = parse(&mut f, "[1,\"x\",null]");
    let empty = parse(&mut f, "[]");
    let elements_of = |v: Value| {
        f.heap
            .header(v.as_object().expect("array"))
            .elements
            .expect("elements")
    };
    let (e, e2, e3) = (elements_of(ints), elements_of(floats), elements_of(mixed));
    assert!(matches!(
        f.heap.elements.get(e),
        Some(ElementsKind::InlineI32 {
            len: 3,
            data: [1, 2, 3]
        })
    ));
    assert!(matches!(
        f.heap.elements.get(e2),
        Some(ElementsKind::PackedF64(_))
    ));
    assert!(matches!(
        f.heap.elements.get(e3),
        Some(ElementsKind::PackedValues(_))
    ));
    assert_eq!(stringify(&f, ints, None).as_deref(), Some("[1,2,3]"));
    assert_eq!(stringify(&f, floats, None).as_deref(), Some("[1,2.5,0]"));
    assert_eq!(
        stringify(&f, mixed, None).as_deref(),
        Some("[1,\"x\",null]")
    );
    assert_eq!(stringify(&f, empty, None).as_deref(), Some("[]"));
}
#[test]
fn enforces_depth_limit_and_rejects_bad_json() {
    let mut f = fixture();
    let ok = format!(
        "{}1{}",
        "[".repeat(MAX_JSON_DEPTH),
        "]".repeat(MAX_JSON_DEPTH)
    );
    assert!(json_parse_into_heap(&ok, &mut f.heap, &mut f.atoms, None, None).is_ok());
    let bad = format!(
        "{}1{}",
        "[".repeat(MAX_JSON_DEPTH + 1),
        "]".repeat(MAX_JSON_DEPTH + 1)
    );
    assert!(json_parse_into_heap(&bad, &mut f.heap, &mut f.atoms, None, None).is_ok());
    for input in [
        "",
        "01",
        "-01",
        "1.",
        "1e",
        "[1,]",
        "{\"a\":1,}",
        "{\"a\" 1}",
        "tru",
        "\"unterminated",
        "\"\u{0001}\"",
        "\"\\x41\"",
        "\"\\u12\"",
        "1,2",
    ] {
        let error =
            json_parse_into_heap(input, &mut f.heap, &mut f.atoms, None, None).expect_err(input);
        assert_eq!(error.kind, ErrorKind::SyntaxError, "{input}");
    }
}
#[test]
fn stringify_rejects_deep_acyclic_nesting_with_range_error() {
    let source = "var a = 1; for (var i = 0; i < 2000; i++) a = [a]; JSON.stringify(a).length";
    assert_eq!(eval(source), "4001");
    let indent = "var a = 1; for (var i = 0; i < 2000; i++) a = [a]; JSON.stringify(a, null, 1)";
    assert_eq!(eval_err(indent), ErrorKind::RangeError);
    let replacer = "var a = 1; for (var i = 0; i < 2000; i++) a = [a]; JSON.stringify(a, function(k, v) { return v; })";
    assert_eq!(eval_err(replacer), ErrorKind::RangeError);
}
#[test]
fn stringify_formats_and_rejects_cycles_and_bigint() {
    let mut f = fixture();
    let value = parse(&mut f, "{\"a\":[1,2],\"b\":{\"c\":1}}");
    assert_eq!(
        stringify(&f, value, Some("  ")).as_deref(),
        Some("{\n  \"a\": [\n    1,\n    2\n  ],\n  \"b\": {\n    \"c\": 1\n  }\n}")
    );
    assert_eq!(
        stringify(&f, Value::from_f64(1e21), None).as_deref(),
        Some("1e+21")
    );
    assert_eq!(
        stringify(&f, Value::from_f64(1e-7), None).as_deref(),
        Some("1e-7")
    );
    assert_eq!(
        stringify(&f, Value::from_f64(1e-6), None).as_deref(),
        Some("0.000001")
    );
    assert_eq!(
        stringify(&f, Value::from_f64(f64::INFINITY), None).as_deref(),
        Some("null")
    );
    assert_eq!(stringify(&f, Value::UNDEFINED, None), None);
    let escaped_special = parse(&mut f, r#""<&>\u0000\u001f""#);
    assert_eq!(
        stringify(&f, escaped_special, None).as_deref(),
        Some(r#""<&>\u0000\u001f""#)
    );
    let function = f
        .heap
        .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::NativeFn));
    f.heap.roots.push(Value::from_object(function));
    let array = parse(&mut f, "[0]");
    let id = array.as_object().expect("array");
    let elements = f.heap.header(id).elements.expect("elements");
    f.heap
        .elements
        .set_elem(elements, 0, Value::from_object(function));
    assert_eq!(stringify(&f, array, None).as_deref(), Some("[null]"));
    let lone = f.heap.strings.intern_utf16(&[0xD800, 0x0041]);
    assert_eq!(
        stringify(&f, Value::from_string(lone), None).as_deref(),
        Some("\"\\ud800A\"")
    );
    let bigint = f.heap.alloc_bigint(crate::bigint::BigInt::from(1));
    let error = json_stringify_value(Value::from_bigint(bigint), &f.heap, &f.atoms, None)
        .expect_err("bigint");
    assert_eq!(error.kind, ErrorKind::TypeError);
    let self_ref = f
        .heap
        .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
    f.heap.set_inline(self_ref, 0, Value::from_object(self_ref));
    let atom = f.atoms.intern("self");
    let mut header = f.heap.header(self_ref);
    header.shape = f
        .heap
        .shapes
        .transition(ShapeId::EMPTY, atom, PropertyFlags::DEFAULT);
    f.heap.set_header(self_ref, &header);
    let error = json_stringify_value(Value::from_object(self_ref), &f.heap, &f.atoms, None)
        .expect_err("cycle");
    assert_eq!(error.kind, ErrorKind::TypeError);
}
#[test]
fn nested_objects_roots_duplicates_proto_and_dict_layout() {
    let mut f = fixture();
    let mut nested = String::new();
    for _ in 0..100 {
        nested.push_str("{\"a\":");
    }
    nested.push('1');
    for _ in 0..100 {
        nested.push('}');
    }
    let value = parse(&mut f, &nested);
    assert_eq!(stringify(&f, value, None).as_deref(), Some(nested.as_str()));
    let duplicate = parse(&mut f, "{\"a\":1,\"a\":2,\"b\":3}");
    assert_eq!(
        stringify(&f, duplicate, None).as_deref(),
        Some("{\"a\":2,\"b\":3}")
    );
    let mut wide = String::from("{");
    for index in 0..=MAX_SHAPE_PROPS {
        if index > 0 {
            wide.push(',');
        }
        wide.push_str(&format!("\"w{index}\":{index}"));
    }
    wide.push('}');
    let dict = parse(&mut f, &wide);
    assert_eq!(
        f.heap.shape_of(dict.as_object().expect("object")),
        ShapeId::DICT
    );
    assert_eq!(stringify(&f, dict, None).as_deref(), Some(wide.as_str()));
    assert_eq!(
        eval("JSON.stringify(JSON.parse('{\"__proto__\":{\"x\":1}}'))"),
        "{\"__proto__\":{\"x\":1}}"
    );
    assert_eq!(
        eval(
            "var o = JSON.parse('{\"__proto__\":{\"x\":1}}'); Object.getPrototypeOf(o) === Object.prototype && ({}).x === undefined && o.__proto__.x === 1"
        ),
        "true"
    );
}
#[test]
fn reviver_sources_follow_overwritten_and_nested_primitives() {
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('{\"a\":[1,2],\"a\":3}', function(k,v,c){ log.push(k+':'+String(c&&c.source)); return v }); log.join(',')"
        ),
        "a:3,:undefined"
    );
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('{\"x\":{\"y\":true}}', function(k,v,c){ log.push((k||'root')+':'+String(c&&c.source)); return v }); log.join(',')"
        ),
        "y:true,x:undefined,root:undefined"
    );
}
#[test]
fn raw_json_primitives_and_rejections_match_parse_errors() {
    for source in ["true", "false", "null", "0", "-1.5e3"] {
        assert_eq!(
            eval(&format!("JSON.stringify(JSON.rawJSON('{source}'))")),
            source
        );
    }
    assert_eq!(eval("JSON.stringify(JSON.rawJSON('\"raw\"'))"), "\"raw\"");
    assert_eq!(eval("JSON.stringify(JSON.rawJSON(7))"), "7");
    for input in [
        "true",
        "false",
        "null",
        "0",
        "-1.5e3",
        "\"text\"",
        "\"a\\nb\"",
    ] {
        assert!(validate_json_primitive(input).is_ok(), "{input}");
    }
    let cases = [
        ("", "invalid JSON.rawJSON text"),
        (" 1", "invalid JSON.rawJSON text"),
        ("1 ", "invalid JSON.rawJSON text"),
        ("{}", "JSON.rawJSON requires a primitive value"),
        ("[1]", "JSON.rawJSON requires a primitive value"),
        ("tru", "Unexpected end of JSON input"),
        (
            "01",
            "Unexpected number in JSON at position 1 (line 1 column 2)",
        ),
        (
            "1 2",
            "Unexpected non-whitespace character after JSON at position 2 (line 1 column 3)",
        ),
        (
            "\"\\x\"",
            "Bad escaped character in JSON at position 2 (line 1 column 3)",
        ),
        (
            "\"\\u12\"",
            "Bad Unicode escape in JSON at position 5 (line 1 column 6)",
        ),
    ];
    for (input, message) in cases {
        let error = validate_json_primitive(input).expect_err(input);
        assert_eq!(
            (error.kind, error.message.as_str()),
            (ErrorKind::SyntaxError, message),
            "{input}"
        );
    }
    assert_eq!(eval_err("JSON.rawJSON('[1]')"), ErrorKind::SyntaxError);
    assert_eq!(eval_err("JSON.rawJSON('')"), ErrorKind::SyntaxError);
    assert_eq!(eval_err("JSON.rawJSON(' 1')"), ErrorKind::SyntaxError);
}
#[test]
fn stringify_ascii_string_and_key_fast_paths_keep_escaping() {
    assert_eq!(
        eval(r#"JSON.stringify({a: 1, b: "x\"\\\n"}, ["a", "b"])"#),
        r#"{"a":1,"b":"x\"\\\n"}"#
    );
    assert_eq!(
        eval(r#"JSON.stringify({at: new Date(0)})"#),
        r#"{"at":"1970-01-01T00:00:00.000Z"}"#
    );
    assert_eq!(
        eval(r#"JSON.stringify({k: "caf\u00e9"})"#),
        "{\"k\":\"caf\u{e9}\"}"
    );
}
#[test]
fn parse_escaped_ascii_and_unicode_paths() {
    assert_eq!(
        eval(r#"JSON.parse('{"a":"x\\\"y\\n\\u0041"}').a"#),
        "x\"y\nA"
    );
    assert_eq!(
        eval(r#"JSON.parse('"\\u00e9\\ud83d\\ude00"')"#),
        "\u{e9}\u{1f600}"
    );
    assert_eq!(eval(r#"JSON.parse('"\\ud800"').charCodeAt(0)"#), "55296");
}
#[test]
fn reviver_rewrites_existing_properties_and_keeps_sources() {
    assert_eq!(
        eval(
            "JSON.stringify(JSON.parse('{\"a\":1,\"b\":2}', function (k, v) { return typeof v === 'number' ? v * 2 : v; }))"
        ),
        r#"{"a":2,"b":4}"#
    );
    assert_eq!(
        eval(
            "var s = ''; JSON.parse('{\"a\":1}', function (k, v, c) { if (k === 'a') s = c.source; return v; }); s"
        ),
        "1"
    );
}
#[test]
#[ignore]
fn bench_double_parse_json() {
    use std::time::Instant;
    let mut nested = String::from("{\"k\":");
    for level in 0..30 {
        nested.push_str(&format!("{{\"level{level}\":["));
        for item in 0..40 {
            if item > 0 {
                nested.push(',');
            }
            nested.push_str(&format!(
                "{{\"v\":{item},\"s\":\"abcdefghijklmnopqrstuvwxyz\"}}"
            ));
        }
        nested.push_str("],\"next\":");
    }
    nested.push_str("null");
    for _ in 0..31 {
        nested.push('}');
    }
    let t0 = Instant::now();
    let mut heap = Heap::new();
    let mut atoms = AtomTable::new();
    for _ in 0..50 {
        let _ = json_parse_into_heap(&nested, &mut heap, &mut atoms, None, None).expect("parse");
    }
    let parse_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let t1 = Instant::now();
    eval("for (var i = 0; i < 5000; i++) JSON.rawJSON('\"raw\"'); 0");
    let raw_ms = t1.elapsed().as_secs_f64() * 1000.0;
    println!(
        "bench_double_parse_json: parse={parse_ms:.2} ms rawJSON={raw_ms:.2} ms total={:.2} ms for {} bytes",
        parse_ms + raw_ms,
        nested.len()
    );
}
#[test]
fn stringify_large_sparse_and_dag_use_fuel() {
    for source in [
        "JSON.stringify(new Array(4294967295))",
        "let a=[]; for(let i=0;i<30;i++) a=[a,a]; JSON.stringify(a)",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine.eval_script(source).expect_err(source);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE, "{source}");
    }
}
#[test]
fn reviver_respects_property_attribute_changes() {
    let helper = "function d(o,k){var x=Object.getOwnPropertyDescriptor(o,k);return x?[x.value,x.writable,x.enumerable,x.configurable]:'none';}";
    assert_eq!(
        eval(&format!(
            "{helper} var o = JSON.parse('{{\"a\":1,\"b\":2}}', function(k,v){{ if(k==='a') Object.defineProperty(this,'b',{{configurable:false}}); if(k==='b') return 22; return v; }}); JSON.stringify([o.a, d(o,'b')])"
        )),
        "[1,[2,true,true,false]]"
    );
    assert_eq!(
        eval(&format!(
            "{helper} var o = JSON.parse('{{\"a\":1,\"b\":2}}', function(k,v){{ if(k==='a') Object.defineProperty(this,'b',{{enumerable:false}}); if(k==='b') return 22; return v; }}); JSON.stringify(d(o,'b'))"
        )),
        "[22,true,true,true]"
    );
    assert_eq!(
        eval(&format!(
            "{helper} var o = JSON.parse('{{\"a\":1,\"b\":2}}', function(k,v){{ if(k==='a') Object.defineProperty(this,'b',{{writable:false}}); if(k==='b') return 22; return v; }}); JSON.stringify(d(o,'b'))"
        )),
        "[22,true,true,true]"
    );
    assert_eq!(
        eval(&format!(
            "{helper} var o = JSON.parse('{{\"a\":1,\"b\":2}}', function(k,v){{ if(k==='a') Object.seal(this); return typeof v==='number'?v+10:v; }}); JSON.stringify([d(o,'a'), d(o,'b')])"
        )),
        "[[1,true,true,false],[2,true,true,false]]"
    );
    assert_eq!(
        eval(&format!(
            "{helper} var a = JSON.parse('[1,2,3,4,5,6]', function(k,v){{ if(k==='0') Object.seal(this); return typeof v==='number'?v+10:v; }}); var b = JSON.parse('[1,2,3,4,5,6]', function(k,v){{ if(k==='0') Object.freeze(this); return typeof v==='number'?v+10:v; }}); JSON.stringify([a, d(a,'1'), b, d(b,'1')])"
        )),
        "[[1,2,3,4,5,6],[2,true,true,false],[1,2,3,4,5,6],[2,false,true,false]]"
    );
    assert_eq!(
        eval(&format!(
            "{helper} var o = JSON.parse('{{\"a\":1,\"b\":2}}', function(k,v){{ if(k==='a') Object.defineProperty(this,'b',{{configurable:false}}); if(k==='b') return; return v; }}); var a = JSON.parse('[1,2,3,4,5,6]', function(k,v){{ if(k==='0') Object.seal(this); if(k==='1') return; return v; }}); JSON.stringify([d(o,'b'), a])"
        )),
        "[[2,true,true,false],[1,2,3,4,5,6]]"
    );
}
#[test]
fn stringify_dedups_replacer_keys() {
    let dedup = r#"
        const keys = [];
        for (let i = 0; i < 200; i++) keys.push("k" + (i % 50));
        const obj = { k0: 1, k1: 2, k49: 3, extra: 4 };
        JSON.stringify(obj, keys)
    "#;
    assert_eq!(eval(dedup), r#"{"k0":1,"k1":2,"k49":3}"#);
}

#[test]
fn stringify_enforces_the_maximum_length_on_utf16_fast_and_slow_paths() {
    let utf16_fast_dag = r#"
        let s = "\u3042".repeat(1024);
        let o = { a: s, b: s };
        for (let i = 0; i < 16; i++) o = { a: o, b: o };
        JSON.stringify(o)
    "#;
    let slow_cap_dag = r#"
        let s = "x".repeat(1024);
        let o = { a: s, b: s };
        for (let i = 0; i < 17; i++) o = { a: o, b: o };
        JSON.stringify(o, (k, v) => v)
    "#;
    for source in [utf16_fast_dag, slow_cap_dag] {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .realm_mut()
            .vm
            .heap
            .strings
            .set_max_string_units(1 << 20);
        let error = engine.eval_script(source).expect_err(source);
        assert_eq!(error.kind, ErrorKind::RangeError, "{source}");
        assert_eq!(error.message, "Invalid string length", "{source}");
    }

    let dedup = r#"
        const keys = [];
        for (let i = 0; i < 200; i++) keys.push("k" + (i % 50));
        const obj = { k0: 1, k1: 2, k49: 3, extra: 4 };
        JSON.stringify(obj, keys)
    "#;
    assert_eq!(eval(dedup), r#"{"k0":1,"k1":2,"k49":3}"#);
}

#[test]
fn stringify_slow_path_guards_reentrant_to_json_and_replacer_depth() {
    let reentrant_to_json = r#"
        let root;
        let leaf = { toJSON() { return JSON.stringify(root); } };
        let cur = leaf;
        for (let i = 0; i < 120; i++) cur = { a: cur };
        root = cur;
        JSON.stringify(root)
    "#;
    assert_eq!(eval_err(reentrant_to_json), ErrorKind::RangeError);

    let reentrant_replacer = r#"
        let root;
        let cur = { end: 1 };
        for (let i = 0; i < 120; i++) cur = { a: cur };
        root = cur;
        function rep(k, v) {
            if (k === "end") return JSON.stringify(root, rep);
            return v;
        }
        JSON.stringify(root, rep)
    "#;
    assert_eq!(eval_err(reentrant_replacer), ErrorKind::RangeError);

    let valid_nested = r#"
        const inner = { toJSON() { return JSON.stringify({ ok: 1 }); } };
        JSON.stringify({ a: { b: inner } })
    "#;
    assert_eq!(eval(valid_nested), r#"{"a":{"b":"{\"ok\":1}"}}"#);
}

#[test]
fn stringify_sparse_array_bounds_fuel_and_length() {
    for source in [
        "JSON.stringify(new Array(1e8))",
        "JSON.stringify(new Array(2**32 - 1))",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine.eval_script(source).expect_err(source);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE, "{source}");
    }
    let error = crate::eval_fresh("JSON.stringify(new Array(2**32 - 1))").expect_err("range");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
    let indented = r#"(function () {
        return JSON.stringify(new Array(2000000), null, 2);
    })()"#;
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine.eval_script(indented).expect_err("indented fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .realm_mut()
        .vm
        .heap
        .strings
        .set_max_string_units(1000);
    let error = engine.eval_script(indented).expect_err("indented length");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
    let stop = r#"(function () {
        var calls = 0, a = [];
        a[0] = { toJSON: function () { calls++; throw new TypeError("stop"); } };
        a.length = 2**32 - 1;
        try { JSON.stringify(a); } catch (e) { return e.name + ":" + e.message + ":" + calls; }
        return "no";
    })()"#;
    assert_eq!(eval(stop), "RangeError:Invalid string length:0");
    let proto = r#"(function () {
        var a = [];
        a[3] = "x";
        Object.defineProperty(Array.prototype, 1, {
            get: function () { return "g"; },
            configurable: true
        });
        try {
            return JSON.stringify(a);
        } finally {
            delete Array.prototype[1];
        }
    })()"#;
    assert_eq!(eval(proto), r#"[null,"g",null,"x"]"#);
    let replacer = r#"(function () {
        var keys = [];
        var a = new Array(3);
        a[1] = "x";
        var r = JSON.stringify(a, function (k, v) { keys.push(k); return v; });
        return r + "|" + keys.slice(1).join(",");
    })()"#;
    assert_eq!(eval(replacer), r#"[null,"x",null]|0,1,2"#);
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine
        .eval_script("JSON.stringify(new Array(1e8), function (k, v) { return v; })")
        .expect_err("replacer function fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}

#[test]
fn stringify_sparse_replacer_list_skips_holes_and_bounds_fuel() {
    let trailing = "let rep = new Array(2**32 - 1); rep[0] = 'a'; \
        JSON.stringify({ a: 1, b: 2 }, rep)";
    for fuel in [u64::MAX, 1_000] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(fuel);
        assert_eq!(
            engine.eval_script(trailing).expect("trailing replacer"),
            r#"{"a":1}"#
        );
    }
    let spread = r#"(function () {
        var rep = new Array(1e5);
        rep[0] = "a";
        rep[99999] = "b";
        return JSON.stringify({ a: 1, b: 2, c: 3 }, rep);
    })()"#;
    assert_eq!(eval(spread), r#"{"a":1,"b":2}"#);
    let proto = r#"(function () {
        var rep = new Array(5);
        rep[0] = "a";
        Array.prototype[2] = "b";
        try {
            return JSON.stringify({ a: 1, b: 2, c: 3 }, rep);
        } finally {
            delete Array.prototype[2];
        }
    })()"#;
    assert_eq!(eval(proto), r#"{"a":1,"b":2}"#);
    let proxy = r#"(function () {
        var rep = new Proxy(new Array(1e8), {});
        return JSON.stringify({ a: 1 }, rep);
    })()"#;
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine.eval_script(proxy).expect_err("proxy replacer fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    let polluted = r#"(function () {
        var rep = new Array(1e8);
        Object.defineProperty(Array.prototype, 1, {
            get: function () { return "a"; },
            configurable: true
        });
        return JSON.stringify({ a: 1 }, rep);
    })()"#;
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine
        .eval_script(polluted)
        .expect_err("polluted replacer fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}

#[test]
fn stringify_non_dense_array_length_limit_order() {
    let order = r#"(function () {
        var out = [], clean = function () { delete Array.prototype[1]; };
        function t(make, c) {
            var l = [], r;
            try { r = "length " + JSON.stringify(make(l)).length; }
            catch (e) { r = e.name + ": " + e.message; }
            if (c) c(); out.push(r + " calls=" + l.length);
        }
        var th = function(l){return{toJSON:function(){l.push(1);throw new TypeError("stop");}};};
        t(function (l) {
            var a = []; a[0] = th(l); a.length = 4294967295; return a;
        });
        [4294967295, 268435456, 268435440].forEach(function (n) {
            t(function (l) {
                Array.prototype[1] = "x"; var a = []; a[0] = th(l); a.length = n; return a;
            }, clean);
        });
        t(function (l) {
            var a = []; Object.defineProperty(a, 0, { enumerable: true,
                get: function () { l.push(1); throw new TypeError("stop"); } });
            a.length = 4294967295; return a;
        });
        [4294967295, 268435440].forEach(function (n) {
            t(function (l) {
                return new Proxy(new Array(n), { get: function (o, k) {
                    if (k === "0") { l.push(1); throw new TypeError("stop"); }
                    return o[k];
                } });
            });
        });
        var args = [[], [null, 2], [function (k, v) { return v; }], [["a"]]];
        function run(n, m) {
            var l = [], r, p = new Proxy([], { get: function (o, k) {
                if (k === "length") return n;
                if (k === "0") { l.push(1); throw new TypeError("stop"); }
                return o[k];
            } });
            try { r = "length " + JSON.stringify.apply(null, [p].concat(args[m])).length; }
            catch (e) { r = e.name + ": " + e.message; }
            out.push(r + " calls=" + l.length);
        }
        for (var m = 0; m < 4; m++) { run(268435444, m); run(268435445, m); }
        run(9007199254740991, 0);
        return out.join("|");
    })()"#;
    let re = "RangeError: Invalid string length calls=0";
    let te = "TypeError: stop calls=1";
    let mut exp = [re, re, re, te, re, re, te].to_vec();
    exp.extend([te, re].repeat(4));
    exp.push(re);
    assert_eq!(eval(order), exp.join("|"));
    let small = r#"(function () {
        function run(n) {
            var l = [], p = new Proxy([], { get: function (o, k) {
                if (k === "length") return n;
                if (k === "0") { l.push(1); throw new TypeError("stop"); }
                return o[k];
            } }), r;
            try { r = JSON.stringify(p); }
            catch (e) { r = e.name + ": " + e.message; }
            return r + " calls=" + l.length;
        }
        return run(500) + "|" + run(501);
    })()"#;
    let expected = "TypeError: stop calls=1|RangeError: Invalid string length calls=0";
    for limit in [1_000u32, 1_001] {
        let mut engine = crate::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        vm.heap.strings.set_max_string_units(limit);
        assert_eq!(engine.eval_script(small).expect("limit"), expected);
    }
    let mut f = fixture();
    let sparse = ElementsKind::Sparse(Box::new(SparseElements::with_len(u32::MAX)));
    let elements = f.heap.alloc_elements(sparse);
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.elements = Some(elements);
    let array = Value::from_object(f.heap.alloc_object(SlabClass::Class0, header));
    let error = json_stringify_value(array, &f.heap, &f.atoms, None).expect_err("sparse");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
}

mod rope_tests {
    use crate::Engine;

    fn engine_with(setup: &str) -> Engine {
        let mut engine = Engine::new().expect("engine");
        engine.eval_script(setup).expect("setup");
        engine
    }

    #[test]
    fn json_stringify_streams_ropes_and_boxed_strings() {
        let mut engine = engine_with(
            r#"var rope = '"'; rope = rope + '\\' + '\n'; var boxed = new String(rope);"#,
        );
        let expected = engine
            .eval_script(r#"JSON.stringify('"\\\n')"#)
            .expect("flat");
        let expected_boxed = engine
            .eval_script(r#"JSON.stringify(new String('"\\\n'))"#)
            .expect("flat boxed");
        assert_eq!(
            engine.eval_script("JSON.stringify(rope)").expect("rope"),
            expected
        );
        assert_eq!(
            engine.eval_script("JSON.stringify(boxed)").expect("boxed"),
            expected_boxed
        );
        let mut pair = Engine::new().expect("engine");
        pair.eval_script(r#"var p = '\ud83d'; p = p + '\ude00';"#)
            .expect("pair");
        assert_eq!(
            pair.eval_script("JSON.stringify(p)").expect("pair rope"),
            pair.eval_script(r#"JSON.stringify('\ud83d\ude00')"#)
                .expect("flat")
        );
    }
}
