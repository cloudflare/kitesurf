// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::Engine;
use crate::counters::{Event, total};

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

/// Every case gets an object that nothing has looked at yet. The last one is what a sloppy
/// function sees as `this`.
fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        for make in [
            "new String('ab')",
            "Object('ab')",
            "(function () { return this }).call('ab')",
        ] {
            let source = format!("(() => {{ const s = {make}; {body} }})()");
            assert_eq!(eval(&source), *expected, "{source}");
        }
    }
}

#[test]
fn boxing_a_string_does_not_name_its_characters() {
    let interns = |length: usize| {
        let mut engine = Engine::new().expect("engine");
        let setup = format!(
            "String.prototype.shout = function () {{ return this.toUpperCase() + this.length + \
             this[1] + this[-1] + this.charAt(0) + typeof this }}; \
             var text = 'ab'.repeat({length}); text.shout()"
        );
        engine.eval_script(&setup).expect("setup");
        let before = total(Event::Intern);
        engine
            .eval_script("text.shout(); text.shout.call(text)")
            .expect("calls");
        total(Event::Intern) - before
    };
    assert_eq!(interns(1000), interns(1));
}

#[test]
fn characters_can_be_listed_and_described() {
    check(&[
        ("return Object.keys(s).join()", "0,1"),
        ("return Object.getOwnPropertyNames(s).join()", "0,1,length"),
        ("return Reflect.ownKeys(s).join()", "0,1,length"),
        ("s.foo = 1; return Object.keys(s).join()", "0,1,foo"),
        (
            "s.foo = 1; let all = ''; for (const k in s) all += k; return all",
            "01foo",
        ),
        ("return Object.entries(s).join(';')", "0,a;1,b"),
        ("return Object.values(s).join()", "a,b"),
        (
            "return JSON.stringify(Object.getOwnPropertyDescriptor(s, '1'))",
            "{\"value\":\"b\",\"writable\":false,\"enumerable\":true,\"configurable\":false}",
        ),
        (
            "return Object.getOwnPropertyDescriptors(s)[1].value + s.propertyIsEnumerable(0)",
            "btrue",
        ),
        (
            "return [s.hasOwnProperty('1'), s.hasOwnProperty(1), s.hasOwnProperty(2), 1 in s, \
             2 in s, '0' in s, Object.hasOwn(s, '01'), Reflect.has(s, '0')].join()",
            "true,true,false,true,false,true,false,true",
        ),
        (
            "return JSON.stringify([s, { s }, { ...s }])",
            "[\"ab\",{\"s\":\"ab\"},{\"0\":\"a\",\"1\":\"b\"}]",
        ),
        ("return Object.assign({}, s)[1]", "b"),
        (
            "return Object.keys(new Proxy(s, {})).join() + new Proxy(s, {})[1]",
            "0,1b",
        ),
    ]);
}

#[test]
fn characters_cannot_be_changed() {
    check(&[
        ("s[0] = 'z'; s['1'] = 'z'; return s[0] + s['1']", "ab"),
        (
            "return (function () { 'use strict'; \
             const fails = (f) => { try { f(); return 'no' } catch (e) { return e.name } }; \
             return [fails(() => { s[0] = 'z' }), fails(() => { delete s[1] }), \
             fails(() => { s.length = 5 }), \
             fails(() => Object.defineProperty(s, '0', { value: 'z' }))].join() })()",
            "TypeError,TypeError,TypeError,TypeError",
        ),
        (
            "Object.defineProperty(s, '0', { value: 'a' }); return s[0]",
            "a",
        ),
        (
            "return [delete s[0], delete s[7], delete s.length, s[0]].join()",
            "false,true,false,a",
        ),
        (
            "return [Reflect.set(s, '0', 'z'), Reflect.defineProperty(s, 1, { value: 'z' }), \
             Reflect.deleteProperty(s, '1'), s[0], s[1]].join()",
            "false,false,false,a,b",
        ),
        (
            "s[5] = 'z'; return [s[5], s[1], s.length, Object.keys(s).join()].join('|')",
            "z|b|2|0,1,5",
        ),
        (
            "Object.freeze(s); return [Object.isFrozen(s), Object.keys(s).join()].join('|')",
            "true|0,1",
        ),
        (
            "Object.preventExtensions(s); s.x = 1; s[4] = 1; \
             return [Object.keys(s).join(), s.x, s[4]].join('|')",
            "0,1||",
        ),
    ]);
}

#[test]
fn a_name_or_a_proxy_finds_the_same_characters_as_an_index() {
    check(&[
        (
            "const key = ['', 1].join(''); return [s[key], Reflect.get(s, key), \
             delete s[key], Reflect.deleteProperty(s, key), s[key]].join()",
            "b,b,false,false,b",
        ),
        (
            "const p = new Proxy(s, {}); return [p[0], p['1'], p[2], p.length, 1 in p, \
             Object.hasOwn(p, '0'), delete p[0], delete p['1'], delete p[2], s[0], s[1]].join()",
            "a,b,,2,true,true,false,false,true,a,b",
        ),
        (
            "const heir = Object.create(new Proxy(s, {})); return [heir[1], '0' in heir].join()",
            "b,true",
        ),
    ]);
}

#[test]
fn a_boxed_string_works_as_a_list_and_as_a_prototype() {
    check(&[
        ("return [].map.call(s, (c, i) => c + i).join()", "a0,b1"),
        (
            "return [].indexOf.call(s, 'b') + [].join.call(s, '-')",
            "1a-b",
        ),
        ("return Array.from(s).concat([...s]).join()", "a,b,a,b"),
        ("return ((...list) => list.join()).apply(null, s)", "a,b"),
        (
            "const o = Object.create(s); o[0] = 'z'; o['1'] = 'z'; \
             return [o[0], o['1'], o.hasOwnProperty(0), 1 in o, o[2]].join()",
            "a,b,false,true,",
        ),
        (
            "const a = []; Object.setPrototypeOf(a, s); a.length = 2; a[0] = 'q'; \
             const failed = (() => { try { [].fill.call(a, 'z') } catch (e) { return e.name } \
             })(); return [a[0], [].join.call(a, '-'), failed].join('|')",
            "a|a-b|TypeError",
        ),
        (
            "return Object.prototype.toString.call(s) + s + s.valueOf()",
            "[object String]abab",
        ),
    ]);
}

#[test]
fn subclasses_of_string_keep_their_fields_apart_from_the_characters() {
    let fields = "class S extends String { x = 1 } const s = new S('ab'); \
                  [s.x, s[1], s.length, Object.keys(s).join()].join('|')";
    assert_eq!(eval(fields), "1|b|2|0,1,x");
    let clash = "class S extends String { 0 = 'z' } \
                 (() => { try { new S('ab') } catch (e) { return e.name } })()";
    assert_eq!(eval(clash), "TypeError");
}

#[test]
fn characters_outside_ascii_are_read_as_code_units() {
    let source = "const units = (s) => [0, 1, 2, 3].map((i) => s[i] && s[i].charCodeAt(0)).join(); \
                  const text = '\\u00e9\\ud83d\\ude00'; const s = new String(text); \
                  const before = units(s); Object.keys(s); [before === units(s), before].join()";
    assert_eq!(eval(source), "true,233,55357,56832,");
}

#[test]
fn a_result_is_serialized_the_same_before_and_after_it_was_listed() {
    use crate::builtins::json_codec::json_stringify_value;
    let expected = "[{\"0\":\"a\",\"1\":\"\\\"\",\"2\":\"\u{e9}\",\"3\":\"\\ud800\",\"x\":1},{}]";
    for look in ["", "Object.keys(s);"] {
        let mut engine = Engine::new().expect("engine");
        let source =
            format!("var s = new String('a\"\\u00e9\\ud800'); s.x = 1; {look} [s, new String('')]");
        let value = engine.eval_value(&source).expect("value");
        let vm = &engine.realm().vm;
        let text = json_stringify_value(value, &vm.heap, &vm.atoms, None).expect("json");
        assert_eq!(text.as_deref(), Some(expected), "{look}");
    }
}
