// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The expected values come from V8. Each case runs in its own realm, as a script.

use alloc::string::ToString;

#[test]
fn hoisted_functions_and_variables_match_v8() {
    let cases = [
        ("l: function f1(){}; typeof f1", "function"),
        ("{ f2(); l: function f2(){} } typeof f2", "function"),
        ("{ var q=f3(); l: function f3(){return 42} } q", "42"),
        (
            "(function(){ var r=[]; { r.push(f()); function f(){return 1} r.push(f()); l: function f(){return 2} r.push(f()) } r.push(f()); return r.join()})()",
            "2,2,2,2",
        ),
        (
            "(function(){ var r=typeof arguments; { function arguments(){} } return r+typeof arguments})()",
            "objectfunction",
        ),
        (
            "(function(){ try{ { let y=f(); function f(){ y } } return 'none' }catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){ try{ let g=()=>y; g(); let y=1; return 'none' }catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){ try{ g(); let y=1; function g(){y=2} return 'none' }catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){ for(let i=0;i<2;i++){ try{ (()=>z)(); }catch(e){ if(i==1) return e.name } let z=1; } return 'none'})()",
            "ReferenceError",
        ),
        (
            "var x='gx';var log='';function g(){try{throw 8}catch(x){eval('var x=42');log+=x}x='g';log+=x}g();log+x",
            "42ggx",
        ),
        (
            "var x='gx';function g(){try{throw 8}catch(x){eval('var x')}return x}g()+x",
            "undefinedgx",
        ),
        (
            "(function(){let r;try{throw 8}catch(x){eval('var x=42');r=x}return r+typeof x+x})()",
            "42undefinedundefined",
        ),
        (
            "function t(a){eval(a);{function arguments(){return 1}}return typeof arguments} t('42')",
            "function",
        ),
        (
            "(function(){ if(1) function f(){return 1} return f()})()",
            "1",
        ),
        (
            "(function(arguments){ {function arguments(){}} return typeof arguments})(1)",
            "number",
        ),
        (
            "(function(a=1){ {function arguments(){}} return typeof arguments})(1)",
            "function",
        ),
        (
            "(function(){ {function arguments(){}} var g=()=>typeof arguments; return g()})(1)",
            "function",
        ),
        (
            "try{throw 1}catch(e1){eval('var e1=2')} typeof e1+('e1' in globalThis)",
            "undefinedtrue",
        ),
        (
            "(function(){try{throw 1}catch(x){eval('var x=2;var y=3')} return [x,y].join()})()",
            ",3",
        ),
        (
            "(function(){var x=5;try{throw 1}catch(x){eval('var x=2')} return x})()",
            "5",
        ),
        (
            "(function(x){try{throw 1}catch(x){eval('var x=2')} return x})(9)",
            "9",
        ),
        (
            "(function(){try{throw 1}catch(x){eval('var x=2');return (()=>x)()} })()",
            "2",
        ),
        (
            "(function(){try{throw 1}catch(x){eval('function x(){}');return typeof x} })()",
            "number",
        ),
        (
            "(function(){try{throw 1}catch(x){eval('function x(){}')}return typeof x })()",
            "function",
        ),
        (
            "(function(){try{throw [1]}catch([x]){try{eval('var x=2')}catch(e){return e.name}} })()",
            "SyntaxError",
        ),
        (
            "(function(){{function f(){return 1} function f(){return 2}} return f()})()",
            "2",
        ),
        (
            "(function(){try{ a(); let y=1; function a(){b()} function b(){y} return 0}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){ let r=[]; function a(){b()} let y=1; function b(){r.push(y)} a(); return r.join()})()",
            "1",
        ),
        (
            "(function(){try{ f(); const C=1; function f(){return C} return f()}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){try{ let r=f(); class C{} function f(){return new C} return 0}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){try{ f(); let y=1; function f(){y++} return 0}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){try{ f(); let y=1; function f(){typeof y} return 0}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){try{ f(); let y=1; function f(){[y]=[1]} return 0}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){try{ f(); let y=1; function f(){(()=>{y=1})()} return 0}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){ let r=0; function f(n){ if(n){y=n} } f(0); let y=3; f(4); return y})()",
            "4",
        ),
        (
            "(function*(){ try{ f(); let y=1; function f(){y} yield 0}catch(e){yield e.name}})().next().value",
            "ReferenceError",
        ),
        (
            "(function(){try{ f(); let {y,z=y}={y:1}; function f(){z} return 0}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(function(){try{ x; l: function x(){} let q=1; return typeof x}catch(e){return e.name}})()",
            "function",
        ),
        (
            "try{(0,eval)('{ l: function dd(){} let dd }')}catch(e){e.name}",
            "SyntaxError",
        ),
        (
            "try{(0,eval)('while(0) l: function dd(){}')}catch(e){e.name}",
            "SyntaxError",
        ),
        (
            "try{(0,eval)('\"use strict\"; l: function dd(){}')}catch(e){e.name}",
            "SyntaxError",
        ),
        (
            "try{(0,eval)('l: function* dd(){}')}catch(e){e.name}",
            "SyntaxError",
        ),
        (
            "try{(0,eval)('l: async function dd(){}')}catch(e){e.name}",
            "SyntaxError",
        ),
        (
            "try{(0,eval)('if(1) a: b: function dd(){}')}catch(e){e.name}",
            "SyntaxError",
        ),
    ];
    for (source, expected) in cases {
        let got = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(got, expected, "{source}");
    }
}
