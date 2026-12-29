// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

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

#[test]
fn bound_construct_reads_new_target_prototype_once() {
    let all_targets = "(() => { \
        const out = []; \
        function run(name, C, args) { \
          const seen = []; \
          function N() {} \
          const NT = new Proxy(N, { \
            get(t, k) { seen.push(String(k)); return t[k]; } \
          }); \
          try { Reflect.construct(C, args, NT); } catch (e) { \
            seen.push(e.name); \
          } \
          out.push(name + ':' + seen.join()); \
        } \
        function F(a) { this.s = a; } \
        class K { constructor(a) { this.a = a; } } \
        class D extends K {} \
        run('plain', F, [1]); \
        run('bound0', F.bind(null), [1]); \
        run('bound1', F.bind(null, 1), []); \
        run('class', K, [1]); \
        run('classbound0', K.bind(null), [1]); \
        run('classbound1', K.bind(null, 1), []); \
        run('derived', D, [1]); \
        run('derivedbound', D.bind(null, 1), []); \
        run('nested', F.bind(null, 1).bind(null, 2), []); \
        run('proxyF', new Proxy(F, {}), [1]); \
        run('Array', Array, [1]); \
        run('ArrayBound', Array.bind(null, 1), []); \
        run('Map', Map, []); \
        run('MapBound', Map.bind(null, []), []); \
        run('Date', Date.bind(null, 1), []); \
        run('Err', Error.bind(null, 'x'), []); \
        run('Fn', Function.bind(null, 'a'), ['return a']); \
        return out.join('|'); \
    })()";
    assert_eq!(
        eval(all_targets),
        "plain:prototype|bound0:prototype|bound1:prototype|class:prototype|\
         classbound0:prototype|classbound1:prototype|derived:prototype|\
         derivedbound:prototype|nested:prototype|proxyF:prototype|Array:prototype|\
         ArrayBound:prototype|Map:prototype|MapBound:prototype,TypeError|\
         Date:prototype|Err:prototype|Fn:prototype"
    );
    let derived_over_bound = "(() => { \
        const seen = []; \
        function F(a, b) { this.a = a; this.b = b; this.nt = new.target; } \
        const NT = new Proxy(function() {}, { \
          get(t, k) { seen.push(String(k)); return t[k]; } \
        }); \
        const EB1 = F.bind(null, 1); EB1.prototype = {}; \
        const EB2 = EB1.bind(null, 2); EB2.prototype = {}; \
        class D1 extends EB1 {} \
        class D2 extends EB2 {} \
        class D3 extends EB1 { constructor(x) { super(x); } } \
        const out = []; \
        for (const [name, C] of [['D1', D1], ['D2', D2], ['D3', D3]]) { \
          seen.length = 0; \
          const d = Reflect.construct(C, [9], NT); \
          out.push([name, d.a, d.b, d.nt === NT, seen.join()].join(',')); \
        } \
        return out.join('|'); \
    })()";
    assert_eq!(
        eval(derived_over_bound),
        "D1,1,9,true,prototype|D2,1,2,true,prototype|D3,1,9,true,prototype"
    );
}

#[test]
fn bound_construct_chains_preserve_arguments_and_new_target() {
    let source = "(() => { \
        function F(a, b, c, d) { \
          this.v = [a, b, c, d].join(':'); this.nt = new.target; \
        } \
        const B1 = F.bind(null, 1); \
        const B2 = B1.bind(null, 2); \
        const B3 = B2.bind(null, 3); \
        const B4 = B3.bind(null); \
        function NT() {} \
        const r1 = new B1(10, 20, 30); \
        const r2 = new B2(20, 30); \
        const r3 = new B3(30); \
        const r4 = new B4(...[40]); \
        const r5 = Reflect.construct(B3, [30], B2); \
        const r6 = Reflect.construct(B3, [30], B1); \
        const r7 = Reflect.construct(B4, [30], NT); \
        return [ \
          r1.v, r1.nt === F, \
          r2.v, r2.nt === F, \
          r3.v, r3.nt === F, \
          r4.v, r4.nt === F, \
          r5.v, r5.nt === F, \
          r6.v, r6.nt === F, \
          r7.v, r7.nt === NT, Object.getPrototypeOf(r7) === NT.prototype \
        ].join('|'); \
    })()";
    assert_eq!(
        eval(source),
        "1:10:20:30|true|1:2:20:30|true|1:2:3:30|true|1:2:3:40|true|\
         1:2:3:30|true|1:2:3:30|true|1:2:3:30|true|true"
    );
}

#[test]
fn bound_construct_prototype_getter_throws_once() {
    let source = "(() => { \
        const log = []; \
        function F(a = (log.push('F-def'), 1)) { log.push('F:' + a); } \
        class K { constructor(a = (log.push('K-def'), 1)) { log.push('K:' + a); } } \
        class D extends K { \
          constructor(a = (log.push('D-def'), 1)) { log.push('D-pre'); super(a); } \
        } \
        const NT = new Proxy(function() {}, { \
          get(t, k) { \
            log.push('NT:' + String(k)); \
            if (k === 'prototype') throw new RangeError('boom'); \
            return t[k]; \
          } \
        }); \
        const out = []; \
        for (const [name, fn] of [ \
          ['F0', F.bind(null)], \
          ['F1', F.bind(null, undefined)], \
          ['K0', K.bind(null)], \
          ['D0', D.bind(null)], \
          ['Arr', Array.bind(null, 1)], \
          ['Err', Error.bind(null, { toString() { log.push('eArg'); return 'm'; } })], \
          ['Date', Date.bind(null, { valueOf() { log.push('dArg'); return 1; } })], \
          ['Map', Map.bind(null, { \
            [Symbol.iterator]() { \
              log.push('mIter'); \
              return { next() { return { done: true }; } }; \
            } \
          })] \
        ]) { \
          log.length = 0; \
          try { Reflect.construct(fn, [], NT); } catch (e) { \
            log.push(e.name + ':' + e.message); \
          } \
          out.push(name + '=' + log.join()); \
        } \
        log.length = 0; \
        function H(x) { log.push('H:' + x + ':' + (new.target === H)); } \
        const BH = H.bind(null, 7); \
        Object.defineProperty(BH, 'prototype', { \
          get() { log.push('BH.proto'); return {}; } \
        }); \
        new BH(8); \
        out.push('BH=' + log.join()); \
        return out.join('|'); \
    })()";
    assert_eq!(
        eval(source),
        "F0=NT:prototype,RangeError:boom|F1=NT:prototype,RangeError:boom|\
         K0=NT:prototype,RangeError:boom|D0=D-def,D-pre,NT:prototype,RangeError:boom|\
         Arr=NT:prototype,RangeError:boom|Err=NT:prototype,RangeError:boom|\
         Date=dArg,NT:prototype,RangeError:boom|Map=NT:prototype,RangeError:boom|\
         BH=H:7:true"
    );
}

#[test]
fn bound_construct_non_constructor_targets_match_v8_errors() {
    let source = "(() => { \
        const arrow = () => {}; \
        const BA = arrow.bind(null); \
        const BA2 = BA.bind(null); \
        const BM = ({ m() {} }).m.bind(null); \
        const mathB = Math.abs.bind(null); \
        const out = []; \
        for (const [name, fn] of [ \
          ['BA', () => new BA()], \
          ['inline', () => new (arrow.bind(null))()], \
          ['BA2', () => new BA2()], \
          ['BM', () => new BM()], \
          ['mathB', () => new mathB()], \
          ['symB', () => new (Symbol.bind(null))()], \
          ['refBA', () => Reflect.construct(BA, [])], \
          ['refBA2', () => Reflect.construct(BA2, [])], \
          ['refMath', () => Reflect.construct(mathB, [])] \
        ]) { \
          try { fn(); out.push(name + ':ok'); } catch (e) { \
            const msg = name.startsWith('ref') ? e.name : e.name + ': ' + e.message; \
            out.push(name + ':' + msg); \
          } \
        } \
        return out.join('|'); \
    })()";
    assert_eq!(
        eval(source),
        "BA:TypeError: BA is not a constructor|\
         inline:TypeError: arrow.bind(...) is not a constructor|\
         BA2:TypeError: BA2 is not a constructor|\
         BM:TypeError: BM is not a constructor|\
         mathB:TypeError: mathB is not a constructor|\
         symB:TypeError: Symbol is not a constructor|\
         refBA:TypeError|refBA2:TypeError|refMath:TypeError"
    );
}
