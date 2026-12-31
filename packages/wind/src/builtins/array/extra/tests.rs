// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;

use crate::{DefaultHost, eval_fresh};

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}"))
}
#[test]
fn flat_and_flat_map_take_dense_arrays_and_leave_exotic_ones_generic() {
    assert_eq!(eval("[[1,2],[3,4,5],[],[6]].flat().join()"), "1,2,3,4,5,6");
    assert_eq!(
        eval("[[1,2],[3,4,5],[],[6]].flatMap(function(x){return x}).join()"),
        "1,2,3,4,5,6"
    );
    assert_eq!(eval("[[[1]],[[2]]].flat(2).join()"), "1,2");
    assert_eq!(eval("[[1,,3]].flat().join()"), "1,3");
    assert_eq!(
        eval(
            "(function(){var r=[1,,3].flatMap(function(x){return [x]}); return r.length+'|'+r.join()})()"
        ),
        "2|1,3"
    );
    assert_eq!(
        eval("(function(){var p=new Proxy([7,8],{}); return [[p],9].flat().join()})()"),
        "7,8,9"
    );
    assert_eq!(eval("[[{length:2,0:'a',1:'b'}]].flat().length"), "1");
}
#[test]
fn dense_kinds_and_mutators_use_fast_paths() {
    assert_eq!(
        eval(
            "(function(){var a=[1,2,3]; a.push(4,5); var p=a.pop(); var s=a.shift(); var u=a.unshift(0); return [a.length,p,s,u,a.join(',')].join('|')})()"
        ),
        "4|5|1|4|0,2,3,4"
    );
    assert_eq!(eval("[1.5,0.5].sort().join(',')"), "0.5,1.5");
    assert_eq!(eval("[true,null,'x'].reverse().join(',')"), "x,,true");
    assert_eq!(
        eval("[10,2,1].sort(function(a,b){return a-b}).join(',')"),
        "1,2,10"
    );
    assert_eq!(eval("[3,1,20,10,2].sort().join(',')"), "1,10,2,20,3");
    assert_eq!(
        eval(
            "(function(){var a=[1,2,3,4,5]; var r=a.splice(1,2,9); return [r.join(','),a.join(',')].join('|')})()"
        ),
        "2,3|1,9,4,5"
    );
    assert_eq!(
        eval(
            "(function(){var a=[1,2,3,4,5]; a.fill(7,1,3); a.copyWithin(0,3); return a.join(',')})()"
        ),
        "4,5,7,4,5"
    );
}
#[test]
fn sparse_holes_follow_property_semantics() {
    assert_eq!(
        eval(
            "(function(){var a=[1,,3]; var seen=[]; a.forEach(function(v,i){seen.push(i)}); var b=a.map(function(x){return x*2}); a.reverse(); return [a.hasOwnProperty(0),a.hasOwnProperty(1),a.hasOwnProperty(2),seen.join(','),b.length,b.hasOwnProperty(1),[1,,3].includes(undefined),[1,,3].indexOf(undefined),[1,,3].lastIndexOf(undefined)].join('|')})()"
        ),
        "true|false|true|0,2|3|false|true|-1|-1"
    );
    assert_eq!(
        eval(
            "(function(){var a=[,2,1,undefined]; a.sort(); return [a.length,Object.keys(a).join(','),a.join(',')].join(':')})()"
        ),
        "4:0,1,2:1,2,,"
    );
    assert_eq!(
        eval("[1,,3].filter(function(){return true}).join(',')"),
        "1,3"
    );
    assert_eq!(eval("[1,,3].slice(1).hasOwnProperty(0)"), "false");
    assert_eq!(eval("[1,,3].concat([4,,6]).join(',')"), "1,,3,4,,6");
}
#[test]
fn generic_array_likes_and_conversions() {
    assert_eq!(
        eval(
            "(function(){var o={length:1,0:'a'}; var n=Array.prototype.push.call(o,'b'); Array.prototype.unshift.call(o,'z'); return [n,o.length,o[0],o[1],o[2]].join('|')})()"
        ),
        "2|3|z|a|b"
    );
    assert_eq!(
        eval(
            "Array.prototype.map.call({0:'a',1:'b',length:2},function(x){return x+'!'}).join(',')"
        ),
        "a!,b!"
    );
    assert_eq!(
        eval("Array.prototype.reduce.call({0:2,1:3,length:2},function(a,b){return a+b},0)"),
        "5"
    );
    assert_eq!(eval("Array.prototype.join.call('abc','-')"), "a-b-c");
    assert_eq!(eval("Array.from('abc').join(',')"), "a,b,c");
    assert_eq!(
        eval("Array.from({length:3},function(_,i){return i*2}).join(',')"),
        "0,2,4"
    );
    assert_eq!(eval("Array.of(1,2,3).join(',')"), "1,2,3");
    assert_eq!(
        eval("Array.isArray([])+':'+Array.isArray({})"),
        "true:false"
    );
    assert_eq!(eval("Array.from([1,,3]).join(',')"), "1,,3");
    assert_eq!(eval("new Array(3).length"), "3");
}
#[test]
fn symbol_iterator_aliases_values() {
    let snapshot = crate::RealmSnapshot::shared().expect("snapshot");
    let mut realm = snapshot.instantiate();
    let proto = Value::from_object(realm.intrinsics.array_proto.expect("array proto"));
    let atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_ITERATOR);
    let values_atom = realm.vm.atoms.intern("values");
    let mut host = DefaultHost;
    let vm = &mut realm.vm;
    let iter = get_property(vm, &mut host, proto, atom).expect("iterator method");
    let values = get_property(vm, &mut host, proto, values_atom).expect("values method");
    assert!(iter.is_object());
    assert_eq!(iter.to_bits(), values.to_bits());
}
const LOOPS: &str = crate::vm::FUEL_EXHAUSTED_MESSAGE;
fn eval_with_fuel(source: &str, fuel: u64) -> (String, u64) {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.fuel = fuel;
    let text = match engine.eval_script(source) {
        Ok(text) => text,
        Err(error) => format!("{:?}: {}", error.kind, error.message),
    };
    (text, engine.realm().vm.fuel)
}
#[test]
fn native_array_work_spends_back_edge_fuel() {
    let generic = "Array.prototype.fill.call({ length: 400 }, 0).length";
    assert_eq!(eval_with_fuel(generic, 1_000), ("400".to_owned(), 900));
    assert_eq!(eval_with_fuel(generic, u64::MAX).1, u64::MAX);
    let dense = "var a = 'x'.repeat(640).split(''); a.reverse(); a.fill('y'); a.indexOf('z')";
    assert_eq!(eval_with_fuel(dense, 1_000), ("-1".to_owned(), 880));
}
#[test]
fn to_locale_string_forwards_locales_and_options() {
    let rows: &[(&str, &str)] = &[
        #[cfg(feature = "intl")]
        (
            "[0].toLocaleString('th-u-nu-thai',{minimumFractionDigits:3})",
            "๐.๐๐๐",
        ),
        (
            "(function(){var got=[];var spy={toLocaleString:function(){got.push(Array.prototype.slice.call(arguments));return 'ok'}};var u={};var a=[spy].toLocaleString(u,u);return a+'|'+got.length+'|'+(got[0][0]===u&&got[0][1]===u&&got[0].length===2)})()",
            "ok|1|true",
        ),
        (
            "(function(){var got=[];var spy={toLocaleString:function(){got.push(arguments.length);return 'x'}};[spy].toLocaleString('en',{},9);[spy].toLocaleString();return got.join(',')+'|'+[1,null,undefined,2].toLocaleString('en-US')})()",
            "2,2|1,,,2",
        ),
        #[cfg(feature = "intl")]
        ("[1234.5].toLocaleString('de-DE')", "1.234,5"),
        (
            "(function(){var o=Object.create(null);o.toLocaleString=function(){return 'custom'};return [o].toLocaleString()+[1,2].toLocaleString('en-US')})()",
            "custom1,2",
        ),
        (
            "(function(){var seen=[];var a=[{toLocaleString:function(l,o){seen.push(l,o);return 'A'}},null,undefined,{toLocaleString:function(l,o){seen.push(l,o);return 'B'}}];var r=a.toLocaleString('de-DE',{minimumFractionDigits:1});return r+'|'+seen.join(',')})()",
            "A,,,B|de-DE,[object Object],de-DE,[object Object]",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
#[test]
fn exhausted_fuel_stops_unbounded_array_loops() {
    let exhausted = (format!("InternalError: {LOOPS}"), 0);
    for source in [
        "Array.prototype.indexOf.call({ length: 2 ** 53 - 1 }, 1)",
        "Array.prototype.shift.call({ length: 2 ** 53 - 1 })",
        "Array(2 ** 32 - 1).join('x'.repeat(1000))",
    ] {
        assert_eq!(eval_with_fuel(source, 1_000), exhausted, "{source}");
    }
    let caught = "var m; try { [].includes.call({ length: 2 ** 40 }, 1) } \
                  catch (e) { m = e.message } m";
    assert_eq!(eval_with_fuel(caught, 1_000), exhausted);
}
#[test]
fn iterator_slots_are_not_page_visible() {
    let rows: &[(&str, &str)] = &[
        (
            "Object.getOwnPropertySymbols(Array.prototype).map(String).sort().join(',')",
            "Symbol(Symbol.iterator),Symbol(Symbol.unscopables)",
        ),
        (
            "Object.getOwnPropertySymbols([].values()).length+'|'+Object.getOwnPropertyNames([].values()).length",
            "0|0",
        ),
        (
            "Object.getOwnPropertySymbols([1,2].keys()).length+'|'+Object.getOwnPropertyNames([1,2].entries()).length",
            "0|0",
        ),
        (
            "(function(){var it=[1,2,3].values(),out=[],s;while(!(s=it.next()).done)out.push(s.value);return out.join(',')+'||'+it.next().done})()",
            "1,2,3||true",
        ),
        (
            "(function(){var a=[10,20],out=[];for(var p of a.entries())out.push(p[0]+':'+p[1]);return [...a.keys()].join(',')+'|'+out.join(',')+'||'+[7,8].values().map(function(x){return x*2}).toArray().join(',')})()",
            "0,1|0:10,1:20||14,16",
        ),
        (
            "(function(){var it=[1,2].values();var o=Object.create(it);try{o.next();return 'none'}catch(e){return e.name}})()",
            "TypeError",
        ),
        (
            "(function(){it=[1,2,3].values();var a=Object.getPrototypeOf(it);return [a[Symbol.toStringTag],Object.prototype.toString.call(it),typeof a.next].join('|')})()",
            "Array Iterator|[object Array Iterator]|function",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn index_conversions_that_change_length_use_generic_paths() {
    let rows = [
        (
            "fill shrink",
            "var a=[1,2,3,4]; a.fill(9,{valueOf:function(){a.length=1;return 1}},4); return a.length+':'+a.join(',')",
            "4:1,9,9,9",
        ),
        (
            "fill grow",
            "var a=[1,2,3,4]; a.fill(9,{valueOf:function(){a.push(5,6);return 1}},4); return a.length+':'+a.join(',')",
            "6:1,9,9,9,5,6",
        ),
        (
            "slice shrink",
            "var b=[1,2,3,4]; var r=b.slice({valueOf:function(){b.length=1;return 0}},4); return r.length+':'+Object.keys(r).join(',')",
            "4:0",
        ),
        (
            "slice grow",
            "var b=[1,2,3,4]; var r=b.slice({valueOf:function(){b.push(5,6);return 0}},4); return r.length+':'+r.join(',')",
            "4:1,2,3,4",
        ),
        (
            "splice shrink",
            "var c=[1,2,3,4]; var r=c.splice({valueOf:function(){c.length=1;return 1}},2,99); return [r.length,Object.keys(r).join(','),c.length,Object.keys(c).join(','),c.join(',')].join('|')",
            "2||3|0,1|1,99,",
        ),
        (
            "splice grow",
            "var c=[1,2,3,4]; var r=c.splice({valueOf:function(){c.push(5,6);return 1}},2,99); return [r.length,r.join(','),c.length,Object.keys(c).join(','),c.join(',')].join('|')",
            "2|2,3|3|0,1,2|1,99,4",
        ),
    ];
    for (name, source, expected) in rows {
        let call = format!("(function(){{{source}}})()");
        assert_eq!(eval(&call), expected, "{name}: {source}");
    }
}

#[test]
fn to_locale_string_breaks_cycles_like_chrome() {
    let rows: &[(&str, &str)] = &[
        ("var a = [1]; a.push(a); return a.toLocaleString()", "1,"),
        ("var a = []; a.push(a); return a.toLocaleString()", ""),
        (
            "var a = [1]; a.push(a, a, 2); return a.toLocaleString()",
            "1,,,2",
        ),
        (
            "var a = [1], b = [2, a]; a.push(b); return a.toLocaleString()",
            "1,2,",
        ),
        ("var x = [1, 2]; return [x, x].toLocaleString()", "1,2,1,2"),
        (
            "var o = { length: 2, 0: 1, toLocaleString: Array.prototype.toLocaleString }; \
             o[1] = o; return o.toLocaleString()",
            "1,",
        ),
        (
            "var a = [1]; \
             a.push({ toLocaleString: function() { return '<' + a.toLocaleString() + '>'; } }); \
             return a.toLocaleString()",
            "1,<>",
        ),
        (
            "var fail = true; \
             var a = [1, { toLocaleString: function() { \
               if (fail) throw new Error('boom'); return 'ok'; \
             } }]; \
             try { a.toLocaleString(); } catch (e) {} \
             fail = false; return a.toLocaleString()",
            "1,ok",
        ),
        (
            "var reads = 0; \
             var o = { get length() { reads++; return 2; }, 0: 1, \
                       toLocaleString: Array.prototype.toLocaleString }; \
             o[1] = o; return o.toLocaleString() + '#' + reads",
            "1,#2",
        ),
        (
            "var first = true; \
             var o = { get length() { if (!first) throw new RangeError('len'); \
                                      first = false; return 1; }, \
                       0: { toLocaleString: function() { return o.toLocaleString(); } }, \
                       toLocaleString: Array.prototype.toLocaleString }; \
             try { o.toLocaleString(); return 'ok'; } catch (e) { return e.name + ':' + e.message; }",
            "RangeError:len",
        ),
        (
            "var a = [1]; var p = new Proxy(a, {}); a.push(p); var r1 = p.toLocaleString(); \
             var b = [1]; var q = new Proxy(b, {}); b.push(b); \
             return r1 + '|' + q.toLocaleString()",
            "1,|1,1,",
        ),
        (
            "var chain = []; \
             for (var i = 0; i < 6; i++) chain.push([i]); \
             for (var i = 0; i < 6; i++) chain[i].push(chain[(i + 1) % 6]); \
             return chain[0].toLocaleString() + '|' + chain[0].toLocaleString()",
            "0,1,2,3,4,5,|0,1,2,3,4,5,",
        ),
    ];
    for (source, expected) in rows {
        let call = format!("(function(){{{source}}})()");
        assert_eq!(eval(&call), *expected, "{source}");
    }
}

#[test]
fn join_and_to_locale_string_share_cycle_detection_across_js_calls() {
    let rows: &[(&str, &str)] = &[
        (
            "var a = [1]; \
             a.push({ toString: function() { return '<' + a.join('-') + '>'; } }); \
             return a.join('-')",
            "1-<>",
        ),
        (
            "var a = [1]; \
             a.push({ toString: function() { return '<' + a.toLocaleString() + '>'; } }); \
             return a.join('-')",
            "1-<>",
        ),
        (
            "var a = [1]; \
             a.push({ toLocaleString: function() { return '<' + a.join('-') + '>'; } }); \
             return a.toLocaleString()",
            "1,<>",
        ),
        (
            "var a = [1]; \
             a.push({ toLocaleString: function() { return a; } }); \
             return a.toLocaleString()",
            "1,",
        ),
        (
            "var a = [1]; var p = new Proxy(a, {}); a.push(p); var r1 = p.join(); \
             var b = [1]; var q = new Proxy(b, {}); b.push(b); \
             return r1 + '|' + q.join()",
            "1,|1,1,",
        ),
        (
            "var a = [1, 2]; \
             var r1 = a.join({ toString: function() { return '[' + a.join('-') + ']'; } }); \
             var r2 = a.join({ toString: function() { return '[' + a.toLocaleString() + ']'; } }); \
             return r1 + '|' + r2",
            "1[1-2]2|1[1,2]2",
        ),
        (
            "var log = []; var a = [1]; \
             a.push({ toString: function() { \
               return a.join({ toString: function() { log.push('sep'); return '|'; } }); \
             } }); \
             return a.join('-') + '#' + log.join(',')",
            "1-#sep",
        ),
        (
            "var a = [1]; \
             a.push({ toString: function() { \
               return a.join({ toString: function() { throw new RangeError('S'); } }); \
             } }); \
             try { a.join('-'); return 'ok'; } catch (e) { return e.name + ':' + e.message; }",
            "RangeError:S",
        ),
        (
            "var fail = true; \
             var a = [1, { toString: function() { \
               if (fail) throw new Error('boom'); return '<' + a.join('-') + '>'; \
             } }]; \
             try { a.join('-'); } catch (e) {} \
             fail = false; return a.join('-')",
            "1-<>",
        ),
        (
            "var c = []; \
             for (var i = 0; i < 6; i++) c.push([i]); \
             for (var i = 0; i < 6; i++) { \
               let next = c[(i + 1) % 6]; \
               c[i].push({ toString: function() { return next.join(','); } }); \
             } \
             return c[0].join(',') + '|' + c[0].join(',')",
            "0,1,2,3,4,5,|0,1,2,3,4,5,",
        ),
        (
            "var a = [1]; \
             a.push({ toString: function() { a[1] = 2; return '<' + a.join('-') + '>'; } }); \
             return a.join('-')",
            "1-<1-2>",
        ),
    ];
    for (source, expected) in rows {
        let call = format!("(function(){{{source}}})()");
        assert_eq!(eval(&call), *expected, "{source}");
    }
}

#[test]
fn join_and_to_locale_string_respect_to_primitive_and_array_overrides() {
    let rows: &[(&str, &str)] = &[
        (
            "var a = [1, 2]; a.toString = function() { return 'X'; }; \
             var b = [1, 2]; b.join = function() { return 'J'; }; \
             var c = [1, 2]; c[Symbol.toPrimitive] = function(h) { return 'P:' + h; }; \
             return [a, b, c].join('|')",
            "X|J|P:string",
        ),
        (
            "var o = { [Symbol.toPrimitive]: function(h) { return 'prim:' + h; }, \
                       toString: function() { return 'ts'; } }; \
             var sep = { [Symbol.toPrimitive]: function(h) { return ':' + h + ':'; }, \
                         toString: function() { return 'ts'; } }; \
             return [o, 2].join(sep)",
            "prim:string:string:2",
        ),
        (
            "return [{ toLocaleString: function() { \
               return { [Symbol.toPrimitive]: function(h) { return 'R:' + h; } }; \
             } }].toLocaleString()",
            "R:string",
        ),
        (
            "var a = [1]; a.toString = function() { return 'CUSTOM'; }; \
             a.push({ toLocaleString: function() { return a; } }); \
             return a.toLocaleString()",
            "1,CUSTOM",
        ),
        (
            "var saved = Array.prototype.join; \
             Array.prototype.join = function() { return 'PROTO'; }; \
             try { return saved.call([[1, 2]], ','); } \
             finally { Array.prototype.join = saved; }",
            "PROTO",
        ),
        (
            "var saved = Array.prototype.toString; \
             Array.prototype.toString = function() { return 'PTS'; }; \
             try { return [[1, 2]].join(','); } \
             finally { Array.prototype.toString = saved; }",
            "PTS",
        ),
        (
            "var bad = { [Symbol.toPrimitive]: function() { return {}; } }; \
             var out = []; \
             for (var f of [ \
               function() { return [bad].join(','); }, \
               function() { return [1, 2].join(bad); }, \
               function() { return [Symbol()].join(','); }, \
               function() { return [[Symbol()]].join(','); }, \
             ]) { try { out.push(f()); } catch (e) { out.push(e.name); } } \
             return out.join('|')",
            "TypeError|TypeError|TypeError|TypeError",
        ),
    ];
    for (source, expected) in rows {
        let call = format!("(function(){{{source}}})()");
        assert_eq!(eval(&call), *expected, "{source}");
    }
}

#[test]
fn flat_descriptor_depths_species_and_array_like() {
    assert_eq!(
        eval("[Array.prototype.flat.length, Array.prototype.flat.name].join('|')"),
        "0|flat"
    );
    assert_eq!(
        eval(
            "[JSON.stringify([1,[2,[3]]].flat(0)),\
              JSON.stringify([1,[2,[3]]].flat(-1)),\
              JSON.stringify([1,[2,[3]]].flat(NaN)),\
              JSON.stringify([1,[2,[3]]].flat(undefined)),\
              JSON.stringify([1,[2,[3]]].flat(1)),\
              JSON.stringify([1,[2,[3]]].flat(Infinity))].join('|')"
        ),
        "[1,[2,[3]]]|[1,[2,[3]]]|[1,[2,[3]]]|[1,2,[3]]|[1,2,[3]]|[1,2,3]"
    );
    assert_eq!(
        eval(
            "(function(){class Sub extends Array{} var f=new Sub([1,2],[3]).flat(); \
              return (f instanceof Sub)+'|'+JSON.stringify(f);})()"
        ),
        "true|[1,2,3]"
    );
    assert_eq!(
        eval("JSON.stringify(Array.prototype.flat.call({length:2,0:[1,2],1:3}))"),
        "[1,2,3]"
    );
}

#[test]
fn flat_depth1_inline_arrays_holes_proxies_and_gc() {
    let script = r#"(function(){
        var basic = JSON.stringify([[1, 2], [3, 4, 5], [], [6]].flat());
        var mixedNum = JSON.stringify([[1, 1.5], [2, 2.5]].flat());
        var depth2 = JSON.stringify([[[1, 2]], [[3], 4]].flat(2));
        var negZero = Object.is([[-0]].flat()[0], -0);
        var hits = 0;
        Object.defineProperty(Array.prototype, 1, {
            configurable: true,
            get: function(){ hits++; return 88; }
        });
        var outerHole = JSON.stringify([[1], , [3]].flat());
        var innerHole = JSON.stringify([[1, , 3], [4]].flat());
        delete Array.prototype[1];
        var rev = Proxy.revocable([1, 2], {});
        rev.revoke();
        var proxyErr = 'none';
        try { [rev.proxy].flat(); } catch (e) { proxyErr = e.name; }
        class Sub extends Array {}
        var sub = new Sub([1, 2], [3, 4]).flat();
        return [
            basic, mixedNum, depth2, negZero, outerHole, innerHole, hits, proxyErr,
            (sub instanceof Sub) + ':' + JSON.stringify(sub)
        ].join('|');
    })()"#;
    assert_eq!(
        eval(script),
        "[1,2,3,4,5,6]|[1,1.5,2,2.5]|[1,2,3,4]|true|[1,88,3]|[1,88,3,4]|2|TypeError|true:[1,2,3,4]"
    );

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("globalThis.flatGc = [['alpha', { v: 1 }], ['beta', { v: 2 }]].flat();")
        .expect("flatGc");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    assert_eq!(
        engine
            .eval_script("flatGc[0] + ':' + flatGc[1].v + ':' + flatGc[2] + ':' + flatGc[3].v")
            .expect("check"),
        "alpha:1:beta:2"
    );
}
