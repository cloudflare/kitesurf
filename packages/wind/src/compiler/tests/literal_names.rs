// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn literal_names_name_methods_and_accessors_after_their_keys() {
    let source = r#"
        var s = Symbol('s'), t = Symbol('t'), anon = Symbol(), log = '';
        var k = { toString: function () { log += 'k'; return 'k'; } };
        var o = { m() {}, *g() {}, async a() {}, 1.5() {}, 'q r'() {}, get x() {}, set x(v) {},
            [s]() {}, [anon]() {}, [k]() {}, [2]() {}, get [t]() {},
            set [Symbol.iterator](v) {} };
        var x = Object.getOwnPropertyDescriptor(o, 'x');
        var d = Object.getOwnPropertyDescriptor(o.m, 'name');
        [o.m.name, o.g.name, o.a.name, o[1.5].name, o['q r'].name, x.get.name, x.set.name,
            o[s].name, o[anon].name, o.k.name, o[2].name, log,
            Object.getOwnPropertyDescriptor(o, t).get.name,
            Object.getOwnPropertyDescriptor(o, Symbol.iterator).set.name,
            d.writable, d.enumerable, d.configurable].join('|')
    "#;
    assert_eq!(
        eval(source),
        "m|g|a|1.5|q r|get x|set x|[s]||k|2|k|get [t]|set [Symbol.iterator]|false|false|true"
    );
}

#[test]
fn literal_names_name_anonymous_function_values_after_their_keys() {
    let source = r#"
        var log = '', s = Symbol('s');
        var k = { toString: function () { log += 'k'; return 'key'; } };
        var o = { f: function () {}, a: () => 0, aa: async () => 0, g: function* () {},
            c: class {}, p: (function () {}), q: (0, function () {}), n: function named() {},
            c2: class { static name() {} }, [s]: () => 0, [k]: function () {},
            __proto__: function () {} };
        [o.f.name, o.a.name, o.aa.name, o.g.name, o.c.name, o.p.name, o.q.name, o.n.name,
            typeof o.c2.name, o[s].name, o.key.name, log, Object.getPrototypeOf(o).name].join()
    "#;
    assert_eq!(eval(source), "f,a,aa,g,c,p,,named,function,[s],key,k,");
    assert_eq!(eval("({ f: function () {} }).f.name"), "f");
    assert_eq!(
        eval("var o = { a: x => x, b: () => 1 }; o.a.name + o.b.name"),
        "ab"
    );
}

#[test]
fn literal_names_distinguish_missing_and_empty_symbol_descriptions() {
    let source = r#"
        var none = Symbol(), empty = Symbol('');
        var o = { get [none]() {}, [empty]() {}, set [empty](v) {} };
        var p = { [empty]: () => 0, [none]: () => 0 };
        [Object.getOwnPropertyDescriptor(o, none).get.name,
            Object.getOwnPropertyDescriptor(o, empty).set.name, p[empty].name, p[none].name].join('|')
    "#;
    assert_eq!(eval(source), "get |set []|[]|");
}

#[test]
fn literal_names_do_not_turn_methods_into_eval_or_script_frames() {
    let source = r#"
        var x = 'outer';
        var o = { eval(x) { return eval('x'); }, script(x) { return eval('x'); } };
        var script = o.script;
        [o.eval('a'), o.script('b'), script('c'), o.eval.name, o.script.name].join()
    "#;
    assert_eq!(eval(source), "a,b,c,eval,script");
}

#[test]
fn literal_names_read_symbol_descriptions_without_page_getters() {
    let source = r#"
        Object.defineProperty(Symbol.prototype, 'description', {
            get: function () { throw new Error('observed'); }
        });
        var s = Symbol('s'), t = Symbol('t'), u = Symbol('u');
        var o = { [s]() {}, get [t]() {}, [u]: () => 0 };
        [o[s].name, Object.getOwnPropertyDescriptor(o, t).get.name, o[u].name].join()
    "#;
    assert_eq!(eval(source), "[s],get [t],[u]");
}
