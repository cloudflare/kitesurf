// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;

fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        // The single-pass compiler rejects array spread, which selects the AST compiler.
        for prefix in ["", "[...[]]; "] {
            let source = format!(
                "(() => {{ {prefix}try {{ return String((0, eval)({body:?})) }} \
                 catch (e) {{ return e.name }} }})()"
            );
            let got = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
            assert_eq!(got, *expected, "{body}");
        }
    }
}

#[test]
fn private_names_follow_class_evaluations_and_member_rules() {
    check(&[
        (
            r#"class A{#x=1;static r(o){return o.#x}} class B{#x=2} A.r(new B)"#,
            "TypeError",
        ),
        (
            r#"const mk=()=>class{#x=1;static r(o){return o.#x}}; const A=mk(),B=mk(); A.r(new A)+','+(()=>{try{return A.r(new B)}catch(e){return e.name}})()"#,
            "1,TypeError",
        ),
        (
            r#"const mk=()=>class{static #m(){return 1} static r(o){return o.#m()}}; const A=mk(),B=mk(); A.r(A)+','+(()=>{try{return A.r(B)}catch(e){return e.name}})()"#,
            "1,TypeError",
        ),
        (
            r#"class C{#x=1;g(){return this.#x}} class D extends C{#x=2;h(){return this.#x}} const d=new D; [d.g(),d.h()].join()"#,
            "1,2",
        ),
        (
            r#"const a=[];for(let i=0;i<2;i++)a.push(class{#x=i;static r(o){return o.#x}}); const [A,B]=a; A.r(new A)+','+B.r(new B)+','+(()=>{try{return A.r(new B)}catch(e){return e.name}})()"#,
            "0,1,TypeError",
        ),
        (
            r#"class O{#x='o';m(){return new (class{#x='i';f(p){return this.#x}})().f()+this.#x}} new O().m()"#,
            "io",
        ),
        (
            r#"class O{#x='o';m(){const s=this;return new (class{#y='i';f(){return this.#y+s.#x}})().f()}} new O().m()"#,
            "io",
        ),
        (
            r#"class C{constructor(){this.f()}} class D extends C{f(){this.#m()}#m(){return 42}} new D()"#,
            "TypeError",
        ),
        (
            r#"class C{f=this.g()} class D extends C{g(){this.#m()}#m(){return 42}} new D()"#,
            "TypeError",
        ),
        (
            r#"class C{constructor(){this.f()}} class D extends C{f(){return this.#m}get #m(){return 42}} new D()"#,
            "TypeError",
        ),
        (
            r#"class A{#f(){return this.#x}#x=1;static same(a,b){return a.#f===b.#f}} A.same(new A,new A)"#,
            "true",
        ),
        (
            r#"class A{#x=1;static r(o){return o.#x}} A.r(Object.create(new A))"#,
            "TypeError",
        ),
        (
            r#"class A{#x=1;#m(){}static has(o){return (#x in o)+','+(#m in o)}} A.has(new A)+','+A.has({})"#,
            "true,true,false,false",
        ),
        (
            r#"class A{#x;static has(o){return #x in o}} A.has(1)"#,
            "TypeError",
        ),
        (r#"class A{#m(){} t(){this.#m=1}} new A().t()"#, "TypeError"),
        (
            r#"let n=0;class A{#m(){} t(){this.#m=n++}} try{new A().t()}catch(e){} n"#,
            "1",
        ),
        (
            r#"class A{get #v(){return 5} set #v(x){this.w=x} t(){this.#v=3;return this.#v+this.w}} new A().t()"#,
            "8",
        ),
        (
            r#"class A{get #v(){return 5} t(){this.#v=3}} new A().t()"#,
            "TypeError",
        ),
        (
            r#"class A{#n=1;inc(){this.#n++;this.#n+=2;this.#n??=9;return this.#n}} new A().inc()"#,
            "4",
        ),
        (
            r#"class A{#m(){return this.k} k=7; t(){return this.#m()+(this?.#m())}} new A().t()"#,
            "14",
        ),
        (
            r#"class A{#m(a,b){} t(){return this.#m.name+this.#m.length}} new A().t()"#,
            "#m2",
        ),
        (
            r#"class A{static #c=1;static #m(){return A.#c} static t(){return this.#m()}} A.t()"#,
            "1",
        ),
        (
            r#"class B{constructor(o){return o}} class A extends B{#x=1;static r(o){return o.#x}} const o={};new A(o);A.r(o)"#,
            "1",
        ),
        (
            r#"class B{constructor(o){return o}} class A extends B{#x=1} const o={};new A(o);new A(o)"#,
            "TypeError",
        ),
        (
            r#"class B{constructor(o){return o}} class A extends B{get #x(){return 1}} const o={};new A(o);new A(o)"#,
            "TypeError",
        ),
        (
            r#"class B{constructor(o){return o}} class A extends B{set #x(v){}} const o={};new A(o);new A(o)"#,
            "TypeError",
        ),
        (
            r#"class A{#x=1;t(){Object.freeze(this);this.#x=4;return this.#x}} new A().t()"#,
            "4",
        ),
        (
            r#"class A{#x=1;j(){return JSON.stringify(this)+Object.keys(this)+Reflect.ownKeys(this).length}} new A().j()"#,
            "{}0",
        ),
        (
            r#"let f;class A{static #x=4;static [(f=(o)=>o.#x,'k')]=1} f(A)"#,
            "4",
        ),
    ]);
}
