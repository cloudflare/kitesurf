// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inferred function and class names from object literals and initializers.

use alloc::string::String;

fn eval(source: &str) -> String {
    super::eval_both(source)
}

#[test]
fn object_literal_member_names() {
    let cases: &[(&str, &str)] = &[
        ("({ id: function(){} }).id.name", "id"),
        ("({ id: () => {} }).id.name", "id"),
        ("({ id: class {} }).id.name", "id"),
        ("({ id: function*(){} }).id.name", "id"),
        (
            r#"Object.getOwnPropertyDescriptor({ get id(){} }, "id").get.name"#,
            "get id",
        ),
        (
            r#"var o = { set id(v){} }; Object.getOwnPropertyDescriptor(o, "id").set.name"#,
            "set id",
        ),
        (
            r#"Object.getOwnPropertyDescriptor({get b(){}},"b").get.name"#,
            "get b",
        ),
        (
            r#"Object.getOwnPropertyDescriptor({set b(v){}},"b").set.name"#,
            "set b",
        ),
        ("({ id(){} }).id.name", "id"),
        ("({m(){}}).m.name", "m"),
        (r#"var k = "x"; ({ [k]: function(){} }).x.name"#, "x"),
        (
            r#"var m = Symbol("method"); ({ [m](){} })[m].name"#,
            "[method]",
        ),
        ("var s = Symbol(); ({ [s]: function(){} })[s].name", ""),
        (
            r#"var s = Symbol("test262"); ({ get [s](){} }); Object.getOwnPropertyDescriptor(({ get [s](){} }), s).get.name"#,
            "get [test262]",
        ),
        (
            "({ [Symbol.iterator]: function(){} })[Symbol.iterator].name",
            "[Symbol.iterator]",
        ),
        (
            "({[Symbol.iterator](){}})[Symbol.iterator].name",
            "[Symbol.iterator]",
        ),
        (r#"({ "a b": function(){} })["a b"].name"#, "a b"),
        ("({ 123: function(){} })[123].name", "123"),
        ("({ x: function x(){} }).x.name", "x"),
        ("var f = function(){}; ({ p: f }).p.name", "f"),
        (r#"({ "*": function*(){} })["*"].name"#, "*"),
        (
            r#"var d = Object.defineProperty({}, "x", {value: function(){}}); Object.getOwnPropertyDescriptor(d, "x").value.name"#,
            "value",
        ),
        ("({set: function(){}}).set.name", "set"),
        ("var o = { m() { return this === o } }; o.m()", "true"),
        (
            "class B { m() { return 1 } }; class C extends B { m() { return super.m() + 1 } }; new C().m()",
            "2",
        ),
        (
            "(function(){ var n; var C = class { static f = (n = this.name) }; return n })()",
            "C",
        ),
        (
            "function C(arg){ this.length = 0 }; [1,2].map(function(){}).length",
            "2",
        ),
        (
            "var n; (function(){ return class { static f = (n = this.name) } })(); n",
            "",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn named_function_expression_binding_assignments() {
    let cases: &[(&str, &str)] = &[
        (
            r#"let r; let f = function F(){ F = 1; return F }; (f() === f) + ":" + (typeof F === "undefined")"#,
            "true:true",
        ),
        (
            r#"let r; let f = function F(){ r = (F = 1); return F }; (f() === f) + ":" + (r === 1)"#,
            "true:true",
        ),
        (
            r#"let r; let f = function F(){ r = (F &&= 5); return F }; (f() === f) + ":" + (r === 5)"#,
            "true:true",
        ),
        (
            r#"let r; let f = function F(){ (() => { F = 1 })(); r = F; return F }; (f() === f) + ":" + (r === f)"#,
            "true:true",
        ),
        (
            r#"let n = 0; let f = function F(){ n += (F = 2); return F }; (f() === f) + ":" + (n === 2)"#,
            "true:true",
        ),
        (
            r#"let f = function F(){ F++; return F }; f() === f"#,
            "true",
        ),
        (
            r#"let f = function F(){ "use strict"; F = 1 }; try { f(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"let f = function F(){ "use strict"; F++; return F }; try { f(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"let f = function F(){ "use strict"; F &&= 1 }; try { f(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (r#"var f = function F(){ return F }; f() === f"#, "true"),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

/// The name does not cost the function its other properties, their order or its `prototype`, and
/// it is not one that makes code look like that of `eval`.
#[test]
fn inferred_names_come_with_the_code() {
    let cases: &[(&str, &str)] = &[
        (
            "var f = function (a, b) {}; Object.getOwnPropertyNames(f).join() + f.name + f.length",
            "length,name,prototypef2",
        ),
        (
            "let g = (a) => a; const h = async () => 1; g.name + h.name + Object.hasOwn(g, 'prototype')",
            "ghfalse",
        ),
        (
            "var x; x = function () {}; x.name + (x.prototype.constructor === x)",
            "xtrue",
        ),
        (
            "var { a = () => 1, b = 2 } = {}; var [c = function () {}] = []; a.name + c.name + ((d = () => 0) => d.name)()",
            "acd",
        ),
        (
            "var named = function own() {}; var w; w ||= () => 1; named.name + w.name",
            "ownw",
        ),
        (
            "var e = () => 1; Object.defineProperty(e, 'name', { value: 'z' }); e.name + delete e.name + e.name",
            "ztrue",
        ),
        (
            "var script = function () { return typeof script + script.name }; script()",
            "functionscript",
        ),
        (
            "var list = []; for (let i = 0; i < 3; i++) { const each = () => i; list.push(each.name + each()) } list.join()",
            "each0,each1,each2",
        ),
        (
            "var bound = function (a, b, c) {}; var twice = bound.bind(null, 1).bind(null, 2); twice.name + twice.length + bound.bind().name",
            "bound bound bound1bound bound",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn anonymous_class_named_evaluation_before_static_elements() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(()=>{class O{c=class{static n=this.name}};return new O().c.n})()"#,
            "c",
        ),
        (
            r#"(()=>{const k="c";class O{[k]=class{static n=this.name}};return new O()[k].n})()"#,
            "c",
        ),
        (
            concat!(
                r#"(()=>{const s=Symbol("s");class O{[s]=class{static n=this.na"#,
                r#"me}};return new O()[s].n})()"#,
            ),
            "[s]",
        ),
        (
            concat!(
                r#"(()=>{const s=Symbol();class O{[s]=class{static n=this.name}"#,
                r#"};return new O()[s].n})()"#,
            ),
            "",
        ),
        (
            r#"(()=>{class O{[0]=class{static n=this.name}};return new O()[0].n})()"#,
            "0",
        ),
        (
            concat!(
                r#"(()=>{class O{#p=class{static n=this.name};get(){return this"#,
                r#".#p.n}};return new O().get()})()"#,
            ),
            "#p",
        ),
        (
            r#"(()=>{const C=class{static C=class{static n=this.name}};return C.C.n})()"#,
            "C",
        ),
        (
            concat!(
                r#"(()=>{const s=Symbol("s");const C=class{static [s]=class{sta"#,
                r#"tic n=this.name}};return C[s].n})()"#,
            ),
            "[s]",
        ),
        (
            concat!(
                r#"(()=>{const s=Symbol();const C=class{static [s]=class{static"#,
                r#" n=this.name}};return C[s].n})()"#,
            ),
            "",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static #p=class{static n=this.name};stat"#,
                r#"ic get(){return this.#p.n}};return C.get()})()"#,
            ),
            "#p",
        ),
        (
            r#"(()=>{const C=class{static{this.n=this.name}};return C.n})()"#,
            "C",
        ),
        (
            r#"(()=>{class O{c=class{static{this.n=this.name}}};return new O().c.n})()"#,
            "c",
        ),
        (
            r#"(()=>{const C=class{static C=class{static{this.n=this.name}}};return C.C.n})()"#,
            "C",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static #p=class{static{this.n=this.name}"#,
                r#"};static get(){return this.#p.n}};return C.get()})()"#,
            ),
            "#p",
        ),
        (
            r#"(()=>{const A=class{static n=this.name};return A.n})()"#,
            "A",
        ),
        (
            r#"(()=>{let H;H=class{static n=this.name};return H.n})()"#,
            "H",
        ),
        (
            r#"(()=>{const C=(class{static n=this.name});return C.n})()"#,
            "C",
        ),
        (
            r#"(()=>{function f(x=class{static n=this.name}){return x.n};return f()})()"#,
            "x",
        ),
        (
            r#"(()=>{const {a=class{static n=this.name}}={};return a.n})()"#,
            "a",
        ),
        (
            r#"(()=>{const [a=class{static n=this.name}]=[];return a.n})()"#,
            "a",
        ),
        (
            r#"(()=>{let a;({a=class{static n=this.name}}={});return a.n})()"#,
            "a",
        ),
        (
            r#"(()=>{let a;[a=class{static n=this.name}]=[];return a.n})()"#,
            "a",
        ),
        (
            r#"(()=>{let a;a||=class{static n=this.name};return a.n})()"#,
            "a",
        ),
        (
            r#"(()=>{let a=1;a&&=class{static n=this.name};return a.n})()"#,
            "a",
        ),
        (
            r#"(()=>{let a;a??=class{static n=this.name};return a.n})()"#,
            "a",
        ),
        (
            r#"(()=>{const o={k:class{static n=this.name}};return o.k.n})()"#,
            "k",
        ),
        (
            r#"(()=>{const o={["q"]:class{static n=this.name}};return o.q.n})()"#,
            "q",
        ),
        (
            concat!(
                r#"(()=>{const s=Symbol("desc");const o={[s]:class{static n=thi"#,
                r#"s.name}};return o[s].n})()"#,
            ),
            "[desc]",
        ),
        (
            r#"(()=>{const s=Symbol();const o={[s]:class{static n=this.name}};return o[s].n})()"#,
            "",
        ),
        (
            concat!(
                r#"(()=>{const o={["__proto__"]:class{static n=this.name}};retu"#,
                r#"rn o["__proto__"].n})()"#,
            ),
            "__proto__",
        ),
        (
            concat!(
                r#"(()=>{using x=class{static [Symbol.dispose](){}static n=this"#,
                r#".name};return x.n})()"#,
            ),
            "x",
        ),
        (r#"(0,class{static n=this.name}).n"#, ""),
        (r#"(true?class{static n=this.name}:0).n"#, ""),
        (r#"(null??class{static n=this.name}).n"#, ""),
        (
            r#"(()=>{const o={};o.c=class{static n=this.name};return o.c.n})()"#,
            "",
        ),
        (
            r#"(()=>{this.c=class{static n=this.name};return this.c.n})()"#,
            "",
        ),
        (
            r#"Object.getPrototypeOf({__proto__:class{static n=this.name}}).n"#,
            "",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn anonymous_class_static_name_members_and_descriptors() {
    let cases: &[(&str, &str)] = &[
        (
            concat!(
                r#"(()=>{const F=class{static a=this.name;static ["name"]="late"#,
                r#"r";static b=this.name};const d=Object.getOwnPropertyDescript"#,
                r#"or(F,"name");return [F.a,F.b,F.name,d.value,d.writable,d.enu"#,
                r#"merable,d.configurable].join(",")})()"#,
            ),
            "F,later,later,later,true,true,true",
        ),
        (
            concat!(
                r#"(()=>{const F=class{static a=this.name;static name="z";stati"#,
                r#"c b=this.name};const d=Object.getOwnPropertyDescriptor(F,"na"#,
                r#"me");return [F.a,F.b,F.name,d.value,d.writable,d.enumerable,"#,
                r#"d.configurable].join(",")})()"#,
            ),
            "F,z,z,z,true,true,true",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static{this.x=this.name}static name="z"}"#,
                r#";return [C.x,C.name].join(",")})()"#,
            ),
            "C,z",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static{this.x=this.name}static ["name"]="#,
                r#""later"};return [C.x,C.name].join(",")})()"#,
            ),
            "C,later",
        ),
        (
            concat!(
                r#"(()=>{const F=class extends Object{static a=this.name;static"#,
                r#" ["name"]="later";static b=this.name};return [F.a,F.b,F.name"#,
                r#"].join(",")})()"#,
            ),
            "F,later,later",
        ),
        (
            concat!(
                r#"(()=>{class O{c=class{static a=this.name;static ["name"]="la"#,
                r#"ter";static b=this.name}};const C=new O().c;return [C.a,C.b,"#,
                r#"C.name].join(",")})()"#,
            ),
            "c,later,later",
        ),
        (
            concat!(
                r#"(()=>{const O=class{static C=class{static a=this.name;static"#,
                r#" ["name"]="later";static b=this.name}};const C=O.C;return [C"#,
                r#".a,C.b,C.name].join(",")})()"#,
            ),
            "C,later,later",
        ),
        (
            concat!(
                r#"(()=>{const s=Symbol("s");const O=class{static [s]=class{sta"#,
                r#"tic a=this.name;static ["name"]="later";static b=this.name}}"#,
                r#";const C=O[s];return [C.a,C.b,C.name].join(",")})()"#,
            ),
            "[s],later,later",
        ),
        (
            concat!(
                r#"(()=>{function f(x=class{static a=this.name;static ["name"]="#,
                r#""later";static b=this.name}){return [x.a,x.b,x.name].join(","#,
                r#"")};return f()})()"#,
            ),
            "x,later,later",
        ),
        (
            concat!(
                r#"(()=>{const {a=class{static x=this.name;static ["name"]="lat"#,
                r#"er";static y=this.name}}={};return [a.x,a.y,a.name].join(",""#,
                r#")})()"#,
            ),
            "a,later,later",
        ),
        (
            concat!(
                r#"(()=>{let a;a||=class{static x=this.name;static ["name"]="la"#,
                r#"ter";static y=this.name};return [a.x,a.y,a.name].join(",")})"#,
                r#"()"#,
            ),
            "a,later,later",
        ),
        (
            concat!(
                r#"(()=>{using x=class{static [Symbol.dispose](){}static a=this"#,
                r#".name;static ["name"]="z";static b=this.name};return [x.a,x."#,
                r#"b,x.name].join(",")})()"#,
            ),
            "x,z,z",
        ),
        (r#"(class{static ["name"]="z"}).name"#, "z"),
        (r#"(0,class{static ["name"]="z"}).name"#, "z"),
        (r#"typeof (class{static ["name"](){}}).name"#, "function"),
        (r#"typeof (0,class{static ["name"](){}}).name"#, "function"),
        (
            concat!(
                r#"(()=>{const C=class{static ["name"](){}};const d=Object.getO"#,
                r#"wnPropertyDescriptor(C,"name");return [typeof d.value,d.writ"#,
                r#"able,d.enumerable,d.configurable].join(",")})()"#,
            ),
            "function,true,false,true",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static get ["name"](){return "g"}static "#,
                r#"x=this.name};const d=Object.getOwnPropertyDescriptor(C,"name"#,
                r#"");return [C.name,C.x,typeof d.get,typeof d.set,d.enumerable"#,
                r#",d.configurable].join(",")})()"#,
            ),
            "g,g,function,undefined,false,true",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static set ["name"](v){}static x=this.na"#,
                r#"me};const d=Object.getOwnPropertyDescriptor(C,"name");return"#,
                r#" [String(C.x),typeof d.get,typeof d.set,d.enumerable,d.confi"#,
                r#"gurable].join(",")})()"#,
            ),
            "undefined,undefined,function,false,true",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static ["name"]=1};const d=Object.getOwn"#,
                r#"PropertyDescriptor(C,"name");return [d.value,d.writable,d.en"#,
                r#"umerable,d.configurable].join(",")})()"#,
            ),
            "1,true,true,true",
        ),
        (
            concat!(
                r#"(()=>{const C=class{};const d=Object.getOwnPropertyDescripto"#,
                r#"r(C,"name");return [d.value,d.writable,d.enumerable,d.config"#,
                r#"urable].join(",")})()"#,
            ),
            "C,false,false,true",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static get ["name"](){return "g"}static "#,
                r#"name="f"};const d=Object.getOwnPropertyDescriptor(C,"name");"#,
                r#"return [d.value,d.writable,d.enumerable,d.configurable].join"#,
                r#"(",")})()"#,
            ),
            "f,true,true,true",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static ["name"](){}static name="f"};cons"#,
                r#"t d=Object.getOwnPropertyDescriptor(C,"name");return [d.valu"#,
                r#"e,d.writable,d.enumerable,d.configurable].join(",")})()"#,
            ),
            "f,true,true,true",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static z(){}static ["name"](){}};return "#,
                r#"Object.getOwnPropertyNames(C).join(",")})()"#,
            ),
            "length,name,prototype,z",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static z(){}static ["name"]=1};return Ob"#,
                r#"ject.getOwnPropertyNames(C).join(",")})()"#,
            ),
            "length,name,prototype,z",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static z(){}static get ["name"](){}};ret"#,
                r#"urn Object.getOwnPropertyNames(C).join(",")})()"#,
            ),
            "length,name,prototype,z",
        ),
        (
            concat!(
                r#"(()=>{const C=class{static z(){}static set ["name"](v){}};re"#,
                r#"turn Object.getOwnPropertyNames(C).join(",")})()"#,
            ),
            "length,name,prototype,z",
        ),
        (
            concat!(
                r#"(()=>{using x=class{static [Symbol.dispose](){}static ["name"#,
                r#""]="z"};return x.name})()"#,
            ),
            "z",
        ),
        (
            concat!(
                r#"(()=>{const orig=Object.defineProperty;let calls=0;Object.de"#,
                r#"fineProperty=function(){calls++;return orig.apply(this,argum"#,
                r#"ents)};try{using x=class{static [Symbol.dispose](){}};return"#,
                r#" calls+","+x.name}finally{Object.defineProperty=orig}})()"#,
            ),
            "0,x",
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; const m = class { static ["name"]() "#,
                r#"{} }; const g = class { static get ["name"]() { return "g" }"#,
                r#" static x = this.name }; const s = class { static set ["name"#,
                r#""](v) {} static x = this.name }; const f = class { static [""#,
                r#"name"] = 1 }; const og = class { static get ["name"]() { ret"#,
                r#"urn "g" } static name = "f" }; const om = class { static ["n"#,
                r#"ame"]() {} static name = "f" }; return [info(m),info(g),info"#,
                r#"(s),info(f),info(og),info(om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; class O_m { p = class { static ["nam"#,
                r#"e"]() {} } } const m = new O_m().p; class O_g { p = class { "#,
                r#"static get ["name"]() { return "g" } static x = this.name } "#,
                r#"} const g = new O_g().p; class O_s { p = class { static set "#,
                r#"["name"](v) {} static x = this.name } } const s = new O_s()."#,
                r#"p; class O_f { p = class { static ["name"] = 1 } } const f ="#,
                r#" new O_f().p; class O_og { p = class { static get ["name"]()"#,
                r#" { return "g" } static name = "f" } } const og = new O_og()."#,
                r#"p; class O_om { p = class { static ["name"]() {} static name"#,
                r#" = "f" } } const om = new O_om().p; return [info(m),info(g),"#,
                r#"info(s),info(f),info(og),info(om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; const O_m = class { static p = class"#,
                r#" { static ["name"]() {} } }; const m = O_m.p; const O_g = cl"#,
                r#"ass { static p = class { static get ["name"]() { return "g" "#,
                r#"} static x = this.name } }; const g = O_g.p; const O_s = cla"#,
                r#"ss { static p = class { static set ["name"](v) {} static x ="#,
                r#" this.name } }; const s = O_s.p; const O_f = class { static "#,
                r#"p = class { static ["name"] = 1 } }; const f = O_f.p; const "#,
                r#"O_og = class { static p = class { static get ["name"]() { re"#,
                r#"turn "g" } static name = "f" } }; const og = O_og.p; const O"#,
                r#"_om = class { static p = class { static ["name"]() {} static"#,
                r#" name = "f" } }; const om = O_om.p; return [info(m),info(g),"#,
                r#"info(s),info(f),info(og),info(om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; class O_m { #p = class { static ["na"#,
                r#"me"]() {} }; get() { return this.#p } } const m = new O_m()."#,
                r#"get(); class O_g { #p = class { static get ["name"]() { retu"#,
                r#"rn "g" } static x = this.name }; get() { return this.#p } } "#,
                r#"const g = new O_g().get(); class O_s { #p = class { static s"#,
                r#"et ["name"](v) {} static x = this.name }; get() { return thi"#,
                r#"s.#p } } const s = new O_s().get(); class O_f { #p = class {"#,
                r#" static ["name"] = 1 }; get() { return this.#p } } const f ="#,
                r#" new O_f().get(); class O_og { #p = class { static get ["nam"#,
                r#"e"]() { return "g" } static name = "f" }; get() { return thi"#,
                r#"s.#p } } const og = new O_og().get(); class O_om { #p = clas"#,
                r#"s { static ["name"]() {} static name = "f" }; get() { return"#,
                r#" this.#p } } const om = new O_om().get(); return [info(m),in"#,
                r#"fo(g),info(s),info(f),info(og),info(om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; class O_m { static #p = class { stat"#,
                r#"ic ["name"]() {} }; static get() { return this.#p } } const "#,
                r#"m = O_m.get(); class O_g { static #p = class { static get [""#,
                r#"name"]() { return "g" } static x = this.name }; static get()"#,
                r#" { return this.#p } } const g = O_g.get(); class O_s { stati"#,
                r#"c #p = class { static set ["name"](v) {} static x = this.nam"#,
                r#"e }; static get() { return this.#p } } const s = O_s.get(); "#,
                r#"class O_f { static #p = class { static ["name"] = 1 }; stati"#,
                r#"c get() { return this.#p } } const f = O_f.get(); class O_og"#,
                r#" { static #p = class { static get ["name"]() { return "g" } "#,
                r#"static name = "f" }; static get() { return this.#p } } const"#,
                r#" og = O_og.get(); class O_om { static #p = class { static [""#,
                r#"name"]() {} static name = "f" }; static get() { return this."#,
                r#"#p } } const om = O_om.get(); return [info(m),info(g),info(s"#,
                r#"),info(f),info(og),info(om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; function f_m(x = class { static ["na"#,
                r#"me"]() {} }) { return x } const m = f_m(); function f_g(x = "#,
                r#"class { static get ["name"]() { return "g" } static x = this"#,
                r#".name }) { return x } const g = f_g(); function f_s(x = clas"#,
                r#"s { static set ["name"](v) {} static x = this.name }) { retu"#,
                r#"rn x } const s = f_s(); function f_f(x = class { static ["na"#,
                r#"me"] = 1 }) { return x } const f = f_f(); function f_og(x = "#,
                r#"class { static get ["name"]() { return "g" } static name = ""#,
                r#"f" }) { return x } const og = f_og(); function f_om(x = clas"#,
                r#"s { static ["name"]() {} static name = "f" }) { return x } c"#,
                r#"onst om = f_om(); return [info(m),info(g),info(s),info(f),in"#,
                r#"fo(og),info(om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; const { p: m = class { static ["name"#,
                r#""]() {} } } = {}; const { p: g = class { static get ["name"]"#,
                r#"() { return "g" } static x = this.name } } = {}; const { p: "#,
                r#"s = class { static set ["name"](v) {} static x = this.name }"#,
                r#" } = {}; const { p: f = class { static ["name"] = 1 } } = {}"#,
                r#"; const { p: og = class { static get ["name"]() { return "g""#,
                r#" } static name = "f" } } = {}; const { p: om = class { stati"#,
                r#"c ["name"]() {} static name = "f" } } = {}; return [info(m),"#,
                r#"info(g),info(s),info(f),info(og),info(om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; const s_m = Symbol("s"); const m = {"#,
                r#" [s_m]: class { static ["name"]() {} } }[s_m]; const s_g = S"#,
                r#"ymbol("s"); const g = { [s_g]: class { static get ["name"]()"#,
                r#" { return "g" } static x = this.name } }[s_g]; const s_s = S"#,
                r#"ymbol("s"); const s = { [s_s]: class { static set ["name"](v"#,
                r#") {} static x = this.name } }[s_s]; const s_f = Symbol("s");"#,
                r#" const f = { [s_f]: class { static ["name"] = 1 } }[s_f]; co"#,
                r#"nst s_og = Symbol("s"); const og = { [s_og]: class { static "#,
                r#"get ["name"]() { return "g" } static name = "f" } }[s_og]; c"#,
                r#"onst s_om = Symbol("s"); const om = { [s_om]: class { static"#,
                r#" ["name"]() {} static name = "f" } }[s_om]; return [info(m),"#,
                r#"info(g),info(s),info(f),info(og),info(om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; const k_m = "c"; class O_m { [k_m] ="#,
                r#" class { static ["name"]() {} } } const m = new O_m()[k_m]; "#,
                r#"const k_g = "c"; class O_g { [k_g] = class { static get ["na"#,
                r#"me"]() { return "g" } static x = this.name } } const g = new"#,
                r#" O_g()[k_g]; const k_s = "c"; class O_s { [k_s] = class { st"#,
                r#"atic set ["name"](v) {} static x = this.name } } const s = n"#,
                r#"ew O_s()[k_s]; const k_f = "c"; class O_f { [k_f] = class { "#,
                r#"static ["name"] = 1 } } const f = new O_f()[k_f]; const k_og"#,
                r#" = "c"; class O_og { [k_og] = class { static get ["name"]() "#,
                r#"{ return "g" } static name = "f" } } const og = new O_og()[k"#,
                r#"_og]; const k_om = "c"; class O_om { [k_om] = class { static"#,
                r#" ["name"]() {} static name = "f" } } const om = new O_om()[k"#,
                r#"_om]; return [info(m),info(g),info(s),info(f),info(og),info("#,
                r#"om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
        (
            concat!(
                r#"(()=>{const info = C => { const p = Object.getOwnPropertyDes"#,
                r#"criptor(C,"name"); return [String(C.x), typeof p.value === ""#,
                r#"function" ? "fn" : String(p.value), typeof p.get, typeof p.s"#,
                r#"et, String(p.writable), String(p.enumerable), String(p.confi"#,
                r#"gurable)].join("/"); }; const k_m = "c"; const O_m = class {"#,
                r#" static [k_m] = class { static ["name"]() {} } }; const m = "#,
                r#"O_m[k_m]; const k_g = "c"; const O_g = class { static [k_g] "#,
                r#"= class { static get ["name"]() { return "g" } static x = th"#,
                r#"is.name } }; const g = O_g[k_g]; const k_s = "c"; const O_s "#,
                r#"= class { static [k_s] = class { static set ["name"](v) {} s"#,
                r#"tatic x = this.name } }; const s = O_s[k_s]; const k_f = "c""#,
                r#"; const O_f = class { static [k_f] = class { static ["name"]"#,
                r#" = 1 } }; const f = O_f[k_f]; const k_og = "c"; const O_og ="#,
                r#" class { static [k_og] = class { static get ["name"]() { ret"#,
                r#"urn "g" } static name = "f" } }; const og = O_og[k_og]; cons"#,
                r#"t k_om = "c"; const O_om = class { static [k_om] = class { s"#,
                r#"tatic ["name"]() {} static name = "f" } }; const om = O_om[k"#,
                r#"_om]; return [info(m),info(g),info(s),info(f),info(og),info("#,
                r#"om)].join(";");})()"#,
            ),
            concat!(
                "undefined/fn/undefined/undefined/true/false/true;g/undefined",
                "/function/undefined/undefined/false/true;undefined/undefined",
                "/undefined/function/undefined/false/true;undefined/1/undefin",
                "ed/undefined/true/true/true;undefined/f/undefined/undefined/",
                "true/true/true;undefined/f/undefined/undefined/true/true/tru",
                "e",
            ),
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
