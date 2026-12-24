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

#[test]
fn dynamic_function_constructors_parse_before_reading_new_target_prototype() {
    let rows: &[(&str, &str)] = &[
        (
            "(function(){\
             var names=['Function','GeneratorFunction','AsyncGeneratorFunction','AsyncFunction'];\
             var ctors=[Function,Object.getPrototypeOf(function*(){}).constructor,\
             Object.getPrototypeOf(async function*(){}).constructor,async function(){}.constructor];\
             var out=[];\
             for(var i=0;i<ctors.length;i++){\
             var count=0;\
             var nt=Object.defineProperty(function(){}.bind(),'prototype',\
             {get:function(){count++;return null;}});\
             var threw='none';\
             try{Reflect.construct(ctors[i],['@error'],nt)}catch(e){threw=e.name}\
             out.push(names[i]+':error:'+threw+':'+count);\
             count=0;\
             var fn=Reflect.construct(ctors[i],['return 1'],nt);\
             out.push(names[i]+':ok:'+typeof fn+':'+count);\
             }return out.join('|');})()",
            "Function:error:SyntaxError:0|Function:ok:function:1|GeneratorFunction:error:SyntaxError:0|GeneratorFunction:ok:function:1|AsyncGeneratorFunction:error:SyntaxError:0|AsyncGeneratorFunction:ok:function:1|AsyncFunction:error:SyntaxError:0|AsyncFunction:ok:function:1",
        ),
        (
            "(function(){\
             var proto={};\
             var nt=Object.defineProperty(function(){}.bind(),'prototype',\
             {get:function(){return proto;}});\
             var ctors=[Function,Object.getPrototypeOf(function*(){}).constructor,\
             Object.getPrototypeOf(async function*(){}).constructor,async function(){}.constructor];\
             var out=[];\
             for(var i=0;i<ctors.length;i++){\
             var fn=Reflect.construct(ctors[i],['return 1'],nt);\
             out.push(Object.getPrototypeOf(fn)===proto);\
             }return out.join('|');})()",
            "true|true|true|true",
        ),
        (
            "(function(){return [Function('return 2')(),\
             typeof Object.getPrototypeOf(function*(){}).constructor('yield 1'),\
             typeof (async function(){}).constructor('return 3'),\
             typeof Object.getPrototypeOf(async function*(){}).constructor('yield 4')]\
             .join('|');})()",
            "2|function|function|function",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn iterator_falls_back_to_its_prototype_when_new_target_prototype_is_not_object() {
    let source = "function N(){} N.prototype = null; \
        var r = Reflect.construct(Iterator, [1], N); \
        var bound = Reflect.construct(Iterator.bind(null), [1], N); \
        [Object.getPrototypeOf(r) === Iterator.prototype, \
         Object.getPrototypeOf(r) === Object.prototype, \
         Object.getPrototypeOf(bound) === Iterator.prototype].join('|')";
    assert_eq!(eval(source), "true|false|true");
}

#[test]
fn reflect_construct_feature_test_observes_the_new_target_prototype() {
    let rows: &[(&str, &str)] = &[
        (
            "function M(){} \
             var value = Reflect.construct(function(){}, [], M); \
             [value instanceof M, Object.getPrototypeOf(value) === M.prototype].join()",
            "true,true",
        ),
        (
            "function M(){} \
             var proxy = new Proxy(function(){}, { \
               construct: function(target, args, newTarget) { \
                 return Reflect.construct(target, args, newTarget); \
               } \
             }); \
             var value = Reflect.construct(proxy, [], M); \
             [value instanceof M, Object.getPrototypeOf(value) === M.prototype].join()",
            "true,true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn mixed_bound_and_proxy_chains_keep_constructor_checks() {
    let source = "let f = function () { if (this) this.ok = 1; return 'r'; }; \
        f = new Proxy(f, {}); \
        f = f.bind(null); \
        f = new Proxy(f, {}); \
        [Array.from.call(f, [1]).length, new f().ok, f()].join('|')";
    assert_eq!(eval(source), "1|1|r");
}

#[test]
fn thousand_proxy_chain_constructs() {
    let source = "let f = function () { this.ok = 1; }; \
        for (let i = 0; i < 1000; i++) f = new Proxy(f, {}); \
        const value = new f(); \
        [value.ok, Object.getPrototypeOf(value) === f.prototype].join('|')";
    assert_eq!(eval(source), "1|true");
}

#[test]
fn very_long_proxy_chain_constructs_or_throws_range_error() {
    let count = if cfg!(feature = "gc_zeal") {
        200
    } else {
        20000
    };
    let source = format!(
        "let f = function () {{ this.ok = 1; }}; \
         for (let i = 0; i < {count}; i++) f = new Proxy(f, {{}}); \
         let out; \
         try {{ out = 'ok:' + new f().ok; }} catch (e) {{ out = e.name + ':' + e.message; }} \
         out"
    );
    let result = crate::eval_fresh(&source).expect("proxy check should finish");
    assert!(
        result == "ok:1" || result.starts_with("RangeError:"),
        "{result}"
    );
}

#[test]
#[cfg(not(feature = "gc_zeal"))]
fn long_proxy_chain_calls_work_and_constructs_hit_stack_limit() {
    let source = "let f = function () { return 1; }; \
        for (let i = 0; i < 100000; i++) f = new Proxy(f, {}); \
        const out = []; \
        try { out.push('call:' + f()); } catch (e) { \
          out.push('call:' + e.name + ':' + e.message); } \
        try { out.push('new:' + typeof new f()); } catch (e) { \
          out.push('new:' + e.name + ':' + e.message); } \
        out.join('|')";
    let result = crate::eval_fresh(source).expect("proxy chain check should finish");
    let mut parts = result.split('|');
    assert_eq!(parts.next(), Some("call:1"), "{result}");
    let constructed = parts.next().unwrap_or("");
    assert!(
        constructed == "new:object" || constructed.starts_with("new:RangeError:"),
        "{result}"
    );
}

#[test]
fn deep_default_derived_chain_constructs_without_stack_overflow() {
    let source = "let C = Array; \
        for (let i = 0; i < 2000; i++) C = class extends C {}; \
        const x = new C(); \
        [Array.isArray(x), Object.getPrototypeOf(x) === C.prototype, x.length].join('|')";
    assert_eq!(eval(source), "true|true|0");
}

#[test]
fn default_derived_ctor_chain_charges_fuel_in_inherited_and_super_calls() {
    for source in ["new C()", "new Sub()"] {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "class Base {} let C = Base;                  for (let i = 0; i < 200; i++) C = class extends C {};                  class Sub extends C { constructor() { super(); } } 0",
            )
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(1);
        let error = engine.eval_script(source).expect_err("fuel");
        assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(engine.realm().vm.fuel, 0);
    }
}
