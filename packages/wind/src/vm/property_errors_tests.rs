// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;

/// Each row is strict code and the error that V8 throws for it.
#[test]
fn refused_writes_match_v8() {
    let rows: &[(&str, &str)] = &[
        (
            "var o=Object.freeze({a:1});o.a=2",
            "TypeError: Cannot assign to read only property 'a' of object '#<Object>'",
        ),
        (
            "var o=Object.freeze([1]);o[0]=2",
            "TypeError: Cannot assign to read only property '0' of object '[object Array]'",
        ),
        (
            "var o=Object.freeze([1]);o[1]=2",
            "TypeError: Cannot add property 1, object is not extensible",
        ),
        (
            "var o=Object.freeze({a:1});o.b=2",
            "TypeError: Cannot add property b, object is not extensible",
        ),
        (
            "var o=Object.preventExtensions({});o['x y']=2",
            "TypeError: Cannot add property x y, object is not extensible",
        ),
        (
            "var o=Object.freeze({a:1});delete o.a",
            "TypeError: Cannot delete property 'a' of #<Object>",
        ),
        (
            "var o=Object.freeze([1]);delete o[0]",
            "TypeError: Cannot delete property '0' of [object Array]",
        ),
        (
            "var o={get a(){return 1}};o.a=2",
            "TypeError: Cannot set property a of #<Object> which has only a getter",
        ),
        (
            "class A{get q(){return 1}};new A().q=2",
            "TypeError: Cannot set property q of #<A> which has only a getter",
        ),
        (
            "class A{static get q(){return 1}};A.q=2",
            "TypeError: Cannot set property q of class A{static get q(){return 1}} which has only a getter",
        ),
        (
            "'abc'.length=1",
            "TypeError: Cannot assign to read only property 'length' of string 'abc'",
        ),
        (
            "'abc'[0]='x'",
            "TypeError: Cannot assign to read only property '0' of string 'abc'",
        ),
        (
            "'abc'.x=1",
            "TypeError: Cannot create property 'x' on string 'abc'",
        ),
        (
            "(5).x=1",
            "TypeError: Cannot create property 'x' on number '5'",
        ),
        (
            "true.x=1",
            "TypeError: Cannot create property 'x' on boolean 'true'",
        ),
        (
            "Math.PI=3",
            "TypeError: Cannot assign to read only property 'PI' of object '#<Object>'",
        ),
        (
            "(()=>1).length=5",
            "TypeError: Cannot assign to read only property 'length' of function '()=>1'",
        ),
        (
            "var s=Symbol('k');var o=Object.freeze({[s]:1});o[s]=2",
            "TypeError: Cannot assign to read only property 'Symbol(k)' of object '#<Object>'",
        ),
        (
            "var s=Symbol('k');var o=Object.freeze({});o[s]=2",
            "TypeError: Cannot add property Symbol(k), object is not extensible",
        ),
        (
            "delete [].length",
            "TypeError: Cannot delete property 'length' of [object Array]",
        ),
        (
            "delete Math.PI",
            "TypeError: Cannot delete property 'PI' of #<Object>",
        ),
        (
            "Object.freeze([1]).push(2)",
            "TypeError: Cannot add property 1, object is not extensible",
        ),
        (
            "Object.freeze([1]).pop()",
            "TypeError: Cannot delete property '0' of [object Array]",
        ),
        (
            "Object.freeze([1,2]).sort()",
            "TypeError: Cannot assign to read only property '0' of object '[object Array]'",
        ),
        (
            "Object.freeze([1]).length=0",
            "TypeError: Cannot assign to read only property 'length' of object '[object Array]'",
        ),
        (
            "Object.freeze([1]).unshift(1)",
            "TypeError: Cannot add property 1, object is not extensible",
        ),
        (
            "new Proxy({},{set(){return false}}).a=1",
            "TypeError: 'set' on proxy: trap returned falsish for property 'a'",
        ),
        (
            "new Proxy({},{deleteProperty(){return false}}).a;delete new Proxy({},{deleteProperty(){return false}}).a",
            "TypeError: 'deleteProperty' on proxy: trap returned falsish for property 'a'",
        ),
        (
            "Object.setPrototypeOf(Object.freeze({}),{})",
            "TypeError: #<Object> is not extensible",
        ),
        (
            "var a={};var b=Object.create(a);a.__proto__=b",
            "TypeError: Cyclic __proto__ value",
        ),
        (
            "class A{}A()",
            "TypeError: Class constructor A cannot be invoked without 'new'",
        ),
        (
            "var A=class{};A()",
            "TypeError: Class constructor A cannot be invoked without 'new'",
        ),
        (
            "class A{constructor(){}}A.call({})",
            "TypeError: Class constructor A cannot be invoked without 'new'",
        ),
        (
            "var o={B:class{}};o.B()",
            "TypeError: Class constructor B cannot be invoked without 'new'",
        ),
        (
            "(class{})()",
            "TypeError: Class constructors cannot be invoked without 'new'",
        ),
        (
            "Object.defineProperty({},'a',{get:1})",
            "TypeError: Getter must be a function: 1",
        ),
        (
            "Object.defineProperty({},'a',{get(){},value:1})",
            "TypeError: Invalid property descriptor. Cannot both specify accessors and a value or writable attribute, #<Object>",
        ),
        (
            "class A extends 1{}",
            "TypeError: Class extends value 1 is not a constructor or null",
        ),
        (
            "class A extends (()=>1){}",
            "TypeError: Class extends value ()=>1 is not a constructor or null",
        ),
        (
            "var F=function(){};F.prototype=3;class A extends F{}",
            "TypeError: Class extends value does not have valid prototype property 3",
        ),
        (
            "var F=function(){};F.prototype=3;({}) instanceof F",
            "TypeError: Function has non-object prototype '3' in instanceof check",
        ),
        (
            "({}) instanceof ({})",
            "TypeError: Right-hand side of 'instanceof' is not callable",
        ),
        (
            "delete null.a",
            "TypeError: Cannot convert undefined or null to object",
        ),
        (
            "var u;delete u[0]",
            "TypeError: Cannot convert undefined or null to object",
        ),
    ];
    for (source, expected) in rows {
        let program = format!("'use strict';{source}");
        let error = crate::eval_fresh(&program).expect_err(source);
        assert_eq!(error.to_string(), *expected, "{source}");
    }
}

#[test]
fn a_refused_delete_converts_its_key_once() {
    let source = "'use strict'; let hits = 0; const key = { toString() { hits++; return 'p' } };
        const seen = []; for (const o of [Object.freeze({ p: 1 }), Object.freeze({}), null]) {
            try { seen.push(delete o[key]) } catch (e) { seen.push(e.name) } seen.push(hits) }
        seen.join()";
    let result = crate::eval_fresh(source);
    assert_eq!(result.as_deref(), Ok("TypeError,1,true,2,TypeError,2"));
}
