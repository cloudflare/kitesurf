// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn array_and_object_use_new_target_prototype() {
    let rows: &[(&str, &str)] = &[
        (
            "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Array.prototype;}}); var out; try{Reflect.construct(Array,[-1],nt); out='no';}catch(e){out=e.name;} out+'|'+log.join()",
            "RangeError|proto",
        ),
        (
            "class A extends Array{}; var a=new A(2); [a.length, a instanceof A, Array.isArray(a), Object.getPrototypeOf(a)===A.prototype].join()",
            "2,true,true,true",
        ),
        (
            "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return 5;}}); Object.getPrototypeOf(Reflect.construct(Array,[1,2],nt))===Array.prototype",
            "true",
        ),
        (
            "class O extends Object{}; var x={a:1}; var o1=new O(x); var o2=Reflect.construct(Object,[{b:2}],O); [o1===x, o1.a===undefined, Object.getPrototypeOf(o1)===O.prototype, o2.b===undefined, Object.getPrototypeOf(o2)===O.prototype].join()",
            "false,true,true,true,true",
        ),
        (
            "class O extends Object{}; var o=new O(); [o instanceof O, Object.getPrototypeOf(o)===O.prototype].join()",
            "true,true",
        ),
        (
            "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); var o=Reflect.construct(Object,[{a:1}],nt); [o.a===undefined, Object.getPrototypeOf(o)===Array.prototype].join()",
            "true,true",
        ),
        ("Array(1,2).join()", "1,2"),
        ("Object(5) instanceof Number", "true"),
        ("new Object(5) instanceof Number", "true"),
        ("var x={a:1}; Object(x)===x", "true"),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
