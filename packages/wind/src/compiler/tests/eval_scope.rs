// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval resolves the caller's variables and declarations.

use alloc::format;
use alloc::string::{String, ToString};

fn run_eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| error.to_string())
}

fn check_bodies(cases: &[(&str, &str)]) {
    for &(body, expected) in cases {
        for prefix in ["", "[...[]]; "] {
            let script = format!("(function(){{ {prefix}{body} }})()");
            let source = format!(
                "(() => {{ try {{ return String((0, eval)({script:?})) }} \
                 catch (e) {{ return e.name ?? String(e) }} }})()"
            );
            let got = run_eval(&source);
            assert_eq!(got, expected, "{body}");
        }
    }
}

fn check_scripts(cases: &[(&str, &str)]) {
    for &(script, expected) in cases {
        for prefix in ["", "[...[]]; "] {
            let script = format!("{prefix}{script}");
            let source = format!(
                "(() => {{ try {{ return String((0, eval)({script:?})) }} \
                 catch (e) {{ return e.name ?? String(e) }} }})()"
            );
            let got = run_eval(&source);
            assert_eq!(got, expected, "{script}");
        }
    }
}

#[test]
fn eval_sees_enclosing_bindings_and_writes() {
    check_bodies(&[
        ("let r=1;return (function(){return eval('r')})()", "1"),
        ("let r=1;(function(){eval('r=2')})();return r", "2"),
        ("let r=1;(()=>{eval('r=2')})();return r", "2"),
        ("let r=1;(()=>{eval('r++')})();return r", "2"),
        ("var r=1;return (()=>()=>eval('r'))()()", "1"),
        (
            "let r=1;class C{m(){return eval('r')}};return new C().m()",
            "1",
        ),
        ("let r=1;class C{x=eval('r')};return new C().x", "1"),
        ("let r=1;class C{static x=eval('r=5')};return r", "5"),
        ("let r=1;class C{static{eval('r=6')}};return r", "6"),
        ("let r=1;return ({get a(){return eval('r')}}).a", "1"),
        (
            "let r=1;return (function(){let q=2;return eval(\"eval('q+r')\")})()",
            "3",
        ),
        (
            "let r=1;return (function(){return eval('(function(){return r})()')})()",
            "1",
        ),
        (
            "let r=1;const f=(function(){return eval('()=>r')})();r=9;return f()",
            "9",
        ),
        (
            "let r=1;const f=(function(){return eval('()=>r++')})();f();f();return r",
            "3",
        ),
        (
            "const f=()=>eval('r');try{f()}catch(e){return e.name}let r=1",
            "ReferenceError",
        ),
        (
            "const f=()=>eval('r=2');try{f()}catch(e){return e.name}let r=1",
            "ReferenceError",
        ),
        (
            "const r=1;try{(()=>eval('r=2'))()}catch(e){return e.name+r}",
            "TypeError1",
        ),
        (
            "const r=1;try{eval('r=2')}catch(e){return e.name+r}",
            "TypeError1",
        ),
        (
            "try{eval('r')}catch(e){return e.name}let r=1",
            "ReferenceError",
        ),
        (
            "try{eval('typeof r')}catch(e){return e.name}let r=1",
            "ReferenceError",
        ),
        (
            "const f=()=>eval('typeof r');try{f()}catch(e){return e.name}const r=1",
            "ReferenceError",
        ),
        (
            "class K{};try{eval('K=1')}catch(e){return e.name}return typeof K",
            "number",
        ),
        (
            "const f=()=>eval('K');try{f()}catch(e){return e.name}class K{}",
            "ReferenceError",
        ),
        (
            "var x='o';return (function(){eval(\"var x='i'\");return x})()",
            "i",
        ),
        (
            "var x='o';(function(){eval(\"var x='i'\")})();return x",
            "o",
        ),
        (
            "var x='o';return (function(){eval(\"var x='i'\");return (()=>x)()})()",
            "i",
        ),
        (
            "var x='o';return (function(){eval(\"var x='i'\");return eval('x')})()",
            "i",
        ),
        (
            "var x='o';return (function(){eval(\"function x(){return 7}\");return x()})()",
            "7",
        ),
        (
            "let x='o';return (function(){eval(\"var x='i'\");return x})()",
            "i",
        ),
        (
            "var x='o';return (function(){'use strict';eval(\"var x='i'\");return x})()",
            "o",
        ),
        (
            "var x='o';const g=function(p){if(p)eval(\"var x='i'\");return x};return g(1)+g(0)+g(1)",
            "ioi",
        ),
        (
            "var x='o';return (function(){const f=()=>x;eval(\"var x='i'\");return f()})()",
            "i",
        ),
        (
            "var x='o';return (function(){eval(\"var x='i'\");delete x;return x})()",
            "o",
        ),
        (
            "var x='o';return (function(){return eval(\"var x='i';x\")+x})()",
            "ii",
        ),
        (
            "var x=1;return (function(){eval('var x=2;x++');return x})()+x",
            "4",
        ),
        (
            "let s='';for(let i=0;i<3;i++){s+=(()=>eval('i'))()}return s",
            "012",
        ),
        (
            "const fs=[];for(let i=0;i<3;i++)fs.push(()=>eval('i'));return fs.map(f=>f()).join()",
            "0,1,2",
        ),
        (
            "const fs=[];for(const i of [4,5])fs.push(function(){return eval('i')});return fs.map(f=>f()).join()",
            "4,5",
        ),
        ("{let b=3;return (()=>eval('b'))()}", "3"),
        ("{let b=3;{let b=4;return (()=>eval('b'))()}}", "4"),
        ("let b=1;{let b=2;(()=>eval('b=5'))()}return b", "1"),
        ("let b=1;{let b=2;return eval('b')}", "2"),
        ("try{throw 5}catch(e){return (()=>eval('e'))()}", "5"),
        (
            "try{throw 5}catch({length:e=6}){return (()=>eval('e'))()}",
            "6",
        ),
        ("switch(1){case 1:let z=8;return (()=>eval('z'))()}", "8"),
        ("return (function(a){return (()=>eval('a'))()})(3)", "3"),
        (
            "return (function(a){return (()=>eval('arguments[0]+a'))()})(3)",
            "6",
        ),
        ("return (function(a,b=()=>eval('a')){return b()})(3)", "3"),
        (
            "return (function(a,b=()=>eval('a')){var a=4;return b()+a})(3)",
            "7",
        ),
        ("return (function(a){eval('a=8');return a})(3)", "8"),
        ("return (function(a){(()=>eval('a=8'))();return a})(3)", "8"),
        (
            "return (function([a],{b}){return (()=>eval('a+b'))()})([3],{b:4})",
            "7",
        ),
        (
            "const o=function rec(n){return n?eval('rec(n-1)'):'end'};return o(2)",
            "end",
        ),
        (
            "const o=function rec(n){return n?(()=>eval('rec(n-1)'))():'end'};return o(2)",
            "end",
        ),
        (
            "class Q{m(){return eval('Q.name')}};return new Q().m()",
            "Q",
        ),
        (
            "const Z=class Q{m(){return eval('Q.name')}};return new Z().m()",
            "Q",
        ),
        ("function a(){return 1}return (()=>eval('a()'))()", "1"),
        (
            "return (()=>eval('later()'))();function later(){return 'h'}",
            "h",
        ),
        ("return eval(\"let a=1;eval('a')\")", "1"),
        ("return eval(\"let a=1;eval('a=3');a\")", "3"),
        ("return eval(\"let a=1;(()=>eval('a'))()\")", "1"),
        ("return eval(\"var a=1;eval('a')\")", "1"),
        ("return eval(\"(function(k){return eval('k')})(5)\")", "5"),
        ("return eval(\"{let q=6;eval('q')}\")", "6"),
        ("return eval(\"for(let i=0;i<2;i++){eval('i')}\")", "1"),
        (
            "return eval(\"const a=1;try{eval('a=2')}catch(e){e.name}\")",
            "TypeError",
        ),
        (
            "const o={w:5};return (new Function('o',\"with(o){return (()=>eval('w'))()}\"))(o)",
            "5",
        ),
        (
            "return (new Function('o',\"var v=2;with(o){return (function(){return eval('v+w')})()}\"))({w:5})",
            "7",
        ),
        (
            "return (function*(){let r=4;yield (()=>eval('r'))()})().next().value",
            "4",
        ),
        (
            "let n=0;(function(){for(let i=0;i<50;i++)eval('n+=i')})();return n",
            "1225",
        ),
        (
            "let a1=1,a2=2,a3=3;return (function(){return (function(){return (function(){return eval('a1+a2+a3')})()})()})()",
            "6",
        ),
        (
            "var u;return (()=>eval('typeof u+typeof zz'))()",
            "undefinedundefined",
        ),
        ("return (()=>{let t=this;return 1})()", "1"),
        (
            "var arguments_=3;return (function(){return eval('arguments_')})()",
            "3",
        ),
        (
            "let x=1;{const y=2;function g(){return eval('x+y')}return g()}",
            "3",
        ),
        (
            "let x=1;return [1,2].map(function(v){return eval('v+x')}).join()",
            "2,3",
        ),
        (
            "let x=0;const inc=function(){eval('x++')};const get=()=>x;inc();inc();return get()",
            "2",
        ),
        (
            "var e=eval;let r=1;return (function(){try{return e('r')}catch(x){return x.name}})()",
            "ReferenceError",
        ),
        (
            "let r=1;return (function(){return eval('var r=r;typeof r')})()",
            "undefined",
        ),
        ("let r=1;return (function(r){return eval('r')})(2)", "2"),
        (
            "let r=1;return (function(){let r=2;return eval('r')})()",
            "2",
        ),
        (
            "let r=1;return (function(){let v=eval('r');let r=2;return v})()",
            "ReferenceError",
        ),
        (
            "var __d={};return (function(m,e){eval('m.x=__d;e.y=1');return m.x===__d&&e.y})({},{})",
            "1",
        ),
    ]);
}

#[test]
fn eval_with_spread_arguments_is_direct() {
    check_bodies(&[
        ("var q=5;return eval(...[\"q\"])", "5"),
        ("var q=5;return eval(\"q\",...[1])", "5"),
        ("var q=5;return eval(...[],\"q\")", "5"),
        ("return eval(...[])", "undefined"),
        ("var q=5;eval(...[\"q=6\"]);return q", "6"),
        ("eval(...[\"var z=3\"]);return z", "3"),
        ("return eval(...[7,\"q\"])", "7"),
        ("var q=5;return (0,eval)(...[\"typeof q\"])", "undefined"),
        (
            "var eval=function(a,b){return a+b};return eval(...[1,2])",
            "3",
        ),
        (
            "var l=[];try{eval(...{[Symbol.iterator](){l.push(\"i\");throw new Error(\"x\")}})}catch(e){l.push(e.message)}return l.join()",
            "i,x",
        ),
        (
            "class A{f=eval(...[\"this\"]);}var a=new A;return a.f===a",
            "true",
        ),
    ]);
}

#[test]
fn eval_assigns_function_expression_name_only_in_strict_mode() {
    check_scripts(&[
        ("let f=function B(){eval('B=1');return B===f};f()", "true"),
        (
            "let f=function B(){'use strict';try{eval('B=1')}catch(e){return e.name}};f()",
            "TypeError",
        ),
    ]);
}

#[test]
fn eval_declares_vars_and_annex_b_blocks() {
    check_scripts(&[
        (
            "var seen=(function(){function g(){return typeof v}function f(){eval('var v=1');return g()}return f()})();seen",
            "undefined",
        ),
        (
            "(function(){let x=1;try{eval('var x=2')}catch(e){return e.name+x}})()",
            "SyntaxError1",
        ),
        (
            "(function(){{let x=1;try{eval('var x=2')}catch(e){return e.name+x}}})()",
            "SyntaxError1",
        ),
        (
            "(function(){try{throw 1}catch(e){eval('var e=2');return e}})()",
            "2",
        ),
        (
            "(function(){try{throw [1]}catch([e]){try{eval('var e=2')}catch(x){return x.name+e}}})()",
            "SyntaxError1",
        ),
        (
            "(function(a,b=eval('var a=1')){return a})(3)",
            "SyntaxError",
        ),
        (
            "(function(){eval('{function f(){return 7}}');return f()})()",
            "7",
        ),
        (
            "(function(){let f=1;eval('{function f(){return 7}}');return f})()",
            "1",
        ),
        (
            "(function(){eval('if(1)function f(){return 7}');return f()})()",
            "7",
        ),
        (
            "(function(){with({v:1}){eval('var v=5')}return typeof v})()",
            "undefined",
        ),
        (
            "(function(){with({v:1}){eval('function v(){}')}return typeof v})()",
            "function",
        ),
        (
            "(function(){eval('var q=1');return [delete q,typeof q].join()})()",
            "true,undefined",
        ),
        (
            "(function(){return (function(){eval('var z=3');return ()=>z})()()})()",
            "3",
        ),
        (
            "(function(){eval('function h(){return this===undefined||this===globalThis}');return h()})()",
            "true",
        ),
        (
            "(function(){'use strict';eval('var s=1');return typeof s})()",
            "undefined",
        ),
        (
            "(function(){return eval('(()=>{let k=2;return eval(\"k\")})()')})()",
            "2",
        ),
        (
            "class A{constructor(){this.q=1}} class B extends A{constructor(){super();this.z=eval('this.q')}} new B().z",
            "1",
        ),
        (
            "(function(){var r='';for(let i=0;i<3;i++){eval('r+=i')}return r})()",
            "012",
        ),
    ]);
}

#[test]
fn eval_reads_private_names_from_enclosing_classes() {
    check_scripts(&[
        ("class A{#x=1;t(){return eval('this.#x')}} new A().t()", "1"),
        (
            "class A{#x=1;t(){return (()=>eval('this.#x=4,#x in this&&this.#x'))()}} new A().t()",
            "4",
        ),
        (
            "class A{#x=1;t(){return eval('class B{#y=2;m(o){return o.#x+this.#y}};new B().m(this)')}} new A().t()",
            "3",
        ),
        (
            "class A{#x=1;t(){return eval('class B{#x=2;m(o){try{return o.#x}catch(e){return e.name}}};new B().m(this)')}} new A().t()",
            "TypeError",
        ),
        (
            "class A{#x=1;t(){return eval(\"eval('this.#x')\")}} new A().t()",
            "1",
        ),
        (
            "class A{#x=1;y=eval('this.#x');t(){return this.y}} new A().t()",
            "1",
        ),
        (
            "class A{t(){try{eval('this.#x')}catch(e){return e.name}}} new A().t()",
            "SyntaxError",
        ),
    ]);
}

#[test]
fn eval_and_dynamic_scope_tdz_checks() {
    check_bodies(&[
        (
            r#"function f(){ g(); let x=1; function g(){ return eval("x") } } try{ f() } catch(e){ return e.name }"#,
            "ReferenceError",
        ),
        (
            r#"with({}){ try{ eval("x") } catch(e){ return e.name } } let x=1"#,
            "ReferenceError",
        ),
        (
            r#"try{ eval("x = 1") } catch(e){ return e.name } let x=0"#,
            "ReferenceError",
        ),
        (
            r#"try{ eval("[x] = [1]") } catch(e){ return e.name } let x=0"#,
            "ReferenceError",
        ),
        (
            r#"try{ eval("for (x of [1]) {}") } catch(e){ return e.name } let x=0"#,
            "ReferenceError",
        ),
        (
            r#"with({}){ try{ [x] = [1] } catch(e){ return e.name } } let x=0"#,
            "ReferenceError",
        ),
        (
            r#"with({}){ try{ ({a: x} = {a: 1}) } catch(e){ return e.name } } let x=0"#,
            "ReferenceError",
        ),
        (
            r#"with({}){ try{ for (x of [1]) {} } catch(e){ return e.name } } let x=0"#,
            "ReferenceError",
        ),
        (
            r#"with({}){ try{ x += 1 } catch(e){ return e.name } } let x=0"#,
            "ReferenceError",
        ),
        (
            r#"with({}){ try{ x++ } catch(e){ return e.name } } let x=0"#,
            "ReferenceError",
        ),
        (
            r#"function f(a = eval("b"), b = 1){} try{ f() } catch(e){ return e.name }"#,
            "ReferenceError",
        ),
        (
            r#"function f(a = eval("a")){} try{ f() } catch(e){ return e.name }"#,
            "ReferenceError",
        ),
        (
            r#"switch(1){ case 1: try{ eval("x") } catch(e){ return e.name } break; case 2: let x=1; }"#,
            "ReferenceError",
        ),
        (
            r#"try{ for (let i = eval("j"), j = 0; i < 1; i++) {} } catch(e){ return e.name }"#,
            "ReferenceError",
        ),
        (
            r#"try{ for (let x of eval("x")) {} } catch(e){ return e.name }"#,
            "ReferenceError",
        ),
        (
            r#"try{ try{ throw {b:1} } catch({ a = eval("b"), b }){} } catch(e){ return e.name }"#,
            "ReferenceError",
        ),
        (
            r#"try{ class A extends eval("A") {} } catch(e){ return e.name }"#,
            "ReferenceError",
        ),
    ]);
}
