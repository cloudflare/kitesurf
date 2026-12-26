// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::error::ErrorKind;
use crate::eval_fresh;

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}"))
}

#[test]
fn change_by_copy_methods_do_not_mutate() {
    assert_eq!(
        eval(
            "(function(){var a=[1,,3]; var r=a.toReversed(); var s=[3,1,2].toSorted(function(x,y){return x-y}); var p=a.toSpliced(1,1,9); var w=a.with(1,8); return [a.length,a.hasOwnProperty(1),r.hasOwnProperty(0),r.hasOwnProperty(1),r.join(','),s.join(','),p.join(','),w.hasOwnProperty(1),w.join(',')].join('|')})()"
        ),
        "3|false|true|true|3,,1|1,2,3|1,9,3|true|1,8,3"
    );
    assert_eq!(eval("[10,2,1].toSorted().join(',')"), "1,10,2");
}
#[test]
fn string_objects_reject_array_mutation() {
    let methods = [
        "reverse()",
        "fill(1)",
        "copyWithin(0,1)",
        "sort()",
        "push(1)",
        "unshift(1)",
        "shift()",
        "pop()",
        "splice(0,1)",
    ];
    for target in ["'abc'", "new String('abc')"] {
        for method in methods {
            let source = format!(
                "(function(){{try{{Array.prototype.{method}.call({target});return 'ok'}}catch(e){{return e.name}}}})()"
            );
            assert_eq!(eval(&source), "TypeError", "{source}");
        }
    }
    assert_eq!(
        eval(
            "(function(){var o={0:'a',1:'b',length:2}; Array.prototype.reverse.call(o); return o[0]+o[1]})()"
        ),
        "ba"
    );
    assert_eq!(eval("[1,2,3].reverse().join(',')"), "3,2,1");
}

#[test]
fn iterators_join_and_formatting() {
    assert_eq!(
        eval(
            "(function(){var a=[10,20]; var it=a.values(); return [it.next().value,it.next().value,it.next().done].join(':')})()"
        ),
        "10:20:true"
    );
    assert_eq!(
        eval(
            "(function(){var it=[10,20].keys(); return [it.next().value,it.next().value].join(':')})()"
        ),
        "0:1"
    );
    assert_eq!(
        eval(
            "(function(){var r=[10].entries().next(); return [r.value[0],r.value[1],r.done].join(':')})()"
        ),
        "0:10:false"
    );
    assert_eq!(
        eval(
            "(function(){var it=Array.prototype.values.call('ab'); return it.next().value+it.next().value+it.next().done})()"
        ),
        "abtrue"
    );
    assert_eq!(eval("[[1,2],[3]].join('|')"), "1,2|3");
    assert_eq!(
        eval("(function(){var a=[1]; a.push(a); return a.join('-')})()"),
        "1-"
    );
    assert_eq!(eval("[1,null,undefined,false].join('-')"), "1---false");
    assert_eq!(eval("[1,,3].toLocaleString()"), "1,,3");
    assert_eq!(eval("[1,2].toString()"), "1,2");
}

#[test]
fn callbacks_flat_and_errors() {
    assert_eq!(
        eval("[[1],[2],[3]].reduceRight(function(a,b){return a.concat(b)},[]).join(',')"),
        "3,2,1"
    );
    assert_eq!(eval("[1,[2,[3]]].flat(Infinity).join(',')"), "1,2,3");
    assert_eq!(
        eval(
            "(function(){var a=[1].flatMap(function(x){return [x,[x]]}); return a.length+':'+Array.isArray(a[1])})()"
        ),
        "2:true"
    );
    assert_eq!(
        eval(
            "(function(){var a=[{k:1,v:'a'},{k:1,v:'b'},{k:0,v:'c'}]; a.sort(function(x,y){return x.k-y.k}); return a.map(function(o){return o.v}).join('')})()"
        ),
        "cab"
    );
    for source in [
        "[].reduce(function(a,b){return a+b})",
        "[1,2].sort(null)",
        "[].map(1)",
        "[1].flatMap(3)",
        "Array.from({length:1}, 5)",
    ] {
        let error = eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
    }
    for source in [
        "new Array(-1)",
        "new Array(4294967296)",
        "[1,2,3].with(3,0)",
    ] {
        let error = eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, ErrorKind::RangeError, "{source}");
    }
}

#[test]
fn map_constructs_species_before_applying_materialize_cap() {
    let rows: &[(&str, &str)] = &[
        (
            "var proxy = new Proxy([], { get(t, property) { if (property === \"length\") return Infinity; function fake(length) { throw new Error(\"invoked:\" + length) } fake[Symbol.species] = fake; return fake } }); try { Array.prototype.map.call(proxy, function(){}) } catch (e) { e.message }",
            "invoked:9007199254740991",
        ),
        (
            "try { Array.prototype.map.call({length: Infinity}, function(){}) } catch (e) { e.constructor.name }",
            "RangeError",
        ),
        (
            "[1,2,3].map(function(x){ return x * 2 }).join(\",\")",
            "2,4,6",
        ),
        (
            "var a = [1,2]; a.constructor = { [Symbol.species]: function(n){ return { length: n, n: n } } }; var r = a.map(function(x){ return x }); r.n + \":\" + r.length",
            "2:2",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(
            eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")),
            *expected,
            "{source}"
        );
    }
}

#[test]
fn concat_dense_fast_path_matches_generic_semantics() {
    let rows: &[(&str, &str)] = &[
        (
            "var holes=[1,,3]; var r=holes.concat([4,,6]); [r.length, r.hasOwnProperty(1), r[5], r.hasOwnProperty(4)].join(',')",
            "6,false,6,false",
        ),
        ("[1,2].concat([3],4).join(',')", "1,2,3,4"),
        (
            "var a=[1,2]; a[Symbol.isConcatSpreadable]=false; a.concat([3]).length",
            "2",
        ),
        (
            "(function(){var a=[1]; a.constructor={ [Symbol.species]: function(n){ return {length:n, n:n} } }; var r=a.concat([2]); return [r.n,r.length].join(',')})()",
            "0,2",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn front_operations_respect_prototype_elements() {
    let rows: &[(&str, &str)] = &[
        (
            "Array.prototype[0]=99; var a=[1]; a.unshift(5); var b=[]; b.push(1); var r=[a.join(','), a.hasOwnProperty(0), b[0], b.hasOwnProperty(0)]; delete Array.prototype[0]; r.join('|')",
            "5,1|true|1|true",
        ),
        (
            "var a=[]; var p=[7]; Object.setPrototypeOf(a,p); a.push(1); [a[0],a[1],a.hasOwnProperty(0),p[0]].join(',')",
            "1,,true,7",
        ),
        (
            "var a=[1]; var p=[7]; Object.setPrototypeOf(a,p); a.push(2); [a[0],a[1],a.length,p[0]].join(',')",
            "1,2,2,7",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn large_and_sparse_arrays_keep_their_length() {
    let rows: &[(&str, &str)] = &[
        (
            "var a=[]; a[1e9]=1; [a.length, a[1e9], a.hasOwnProperty(0)].join(',')",
            "1000000001,1,false",
        ),
        (
            "var b=new Array(1e9); b[999999999]=5; var p=b.pop(); [p,b.length,b[999999999]].join(',')",
            "5,999999999,",
        ),
        (
            "var c=[1,2,3]; c.length=1e9; var l=c.length; var n=c.push(4); [l,n,c.length,c[1e9]].join(',')",
            "1000000000,1000000001,1000000001,4",
        ),
        (
            "var d=[]; d.length=4294967295; [d.length,d[0],d.hasOwnProperty(0)].join(',')",
            "4294967295,,false",
        ),
        (
            "var f=[]; for(var i=1023;i>=0;i--) f[i]=i; [f.length,f[0],f[1023],f.hasOwnProperty(500)].join(',')",
            "1024,0,1023,true",
        ),
        (
            "var e=[]; for(var i=100000;i>=0;i--) e[i]=i; [e.length,e[0],e[50000],e[100000],e.hasOwnProperty(7)].join(',')",
            "100001,0,50000,100000,true",
        ),
        (
            "var g=new Array(100000); Object.defineProperty(Array.prototype,99999,{get:function(){return 42},configurable:true}); var v=g[99999]; delete Array.prototype[99999]; [v,99999 in g,g.hasOwnProperty(99999)].join(',')",
            "42,false,false",
        ),
        (
            "var arr=[]; for(var i=0;i<100000;i++)arr.push(i); var fz=Object.freeze(arr); var r=[fz.length,fz[99999],Object.isFrozen(fz),Object.isSealed(fz)]; try{fz.push(1); r.push('ok')}catch(e){r.push(e.name)} r.join(',')",
            "100000,99999,true,true,TypeError",
        ),
        (
            "var arr=[]; for(var i=0;i<100000;i++)arr.push(i); var sl=Object.seal(arr); var r=[sl.length,sl[99999],Object.isSealed(sl),Object.isFrozen(sl)]; try{sl.push(1); r.push('ok')}catch(e){r.push(e.name)} r.join(',')",
            "100000,99999,true,false,TypeError",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn sparse_and_hole_arrays_allocate_only_their_storage() {
    for source in [
        "var a=[]; a[1e9]=1;",
        "var a=new Array(1e9);",
        "var a=[]; a.length=1e9;",
        "var a=[]; a.length=4294967295;",
        "var a=new Array(100000);",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        let before = engine.realm().vm.heap.live_bytes();
        engine.eval_script(source).expect(source);
        let after = engine.realm().vm.heap.live_bytes();
        assert!(
            after.saturating_sub(before) < 4 * 1024 * 1024,
            "{source}: grew by {} bytes",
            after.saturating_sub(before)
        );
    }
}

#[test]
fn flat_is_iterative_for_deep_nesting() {
    let rows: &[(&str, &str)] = &[
        (
            "var x=0; for(var i=0;i<500;i++) x=[x]; String([x].flat(Infinity))",
            "0",
        ),
        ("[[1,[2,[3]]]].flat(2).join(',')", "1,2,3"),
        ("[1,,3,[,,[4]]].flat(2).length", "3"),
        (
            "var x=0; for(var i=0;i<2000;i++) x=[x]; String([x].flat(Infinity))",
            "0",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn json_stringify_reads_inherited_elements_for_holes() {
    let rows: &[(&str, &str)] = &[
        ("JSON.stringify([1,,3])", "[1,null,3]"),
        (
            "Array.prototype[1]=77; JSON.stringify([1,,3])+JSON.stringify([,[,2]])",
            "[1,77,3][null,[null,2]]",
        ),
        (
            "var n=0; Object.defineProperty(Array.prototype,1,{get(){return ++n}}); JSON.stringify([1,,3])+n",
            "[1,1,3]1",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn collections_read_holes_and_getters_of_an_array() {
    assert_eq!(
        eval(
            "const list = [1, , 3]; let calls = 0; \
         Object.defineProperty(list, 2, { get() { calls++; return 7; } }); \
         Array.prototype[1] = 5; const got = [...new Set(list)].join(); \
         delete Array.prototype[1]; got + '|' + calls"
        ),
        "1,5,7|1",
    );
}

/// An array with a restricted property keeps its names in a dictionary, and there only the names
/// of indices count for its length.
#[test]
fn names_that_only_look_like_indices_do_not_count_for_the_length() {
    for name in ["007", "+5", "00", "4294967295", "1e3", " 1", "-1"] {
        let source = format!(
            "const a = [1, 2]; Reflect.defineProperty(a, 'x', {{ value: 1 }}); a['{name}'] = 'name';
             const before = a.length; a.push(3);
             [before, a.length, a[2], a['{name}'], a.indexOf(3), a.slice().length, [...a].length].join()"
        );
        assert_eq!(eval(&source), "2,3,3,name,2,3,3", "{name}");
    }
}

#[test]
fn concat_skips_spreadable_items_above_u32_max() {
    let rows: &[(&str, &str)] = &[
        (
            "(() => { const r = Array.prototype.concat.call(\
             {[Symbol.isConcatSpreadable]: true, length: 2**53 - 1}, [1]); \
             return [Array.isArray(r), r.length, r[0]].join(','); })()",
            "true,1,1",
        ),
        (
            "(() => { const log = []; const p = new Proxy(\
             {[Symbol.isConcatSpreadable]: true, 0: 'a', length: 2**32}, { \
             get(t, k, r) { log.push('get:' + String(k)); return Reflect.get(t, k, r); }, \
             has(t, k) { log.push('has:' + String(k)); return Reflect.has(t, k); } }); \
             const r = Array.prototype.concat.call(p, [1]); \
             return JSON.stringify(r) + '|' + log.join(','); })()",
            "[1]|get:Symbol(Symbol.isConcatSpreadable),get:length",
        ),
        (
            "(() => { try { [1].concat({[Symbol.isConcatSpreadable]: true, length: 2**53 - 1}); \
             return 'ok'; } catch (e) { return e.name; } })()",
            "TypeError",
        ),
        (
            "JSON.stringify([1].concat(\
             {[Symbol.isConcatSpreadable]: true, 0: 'a', length: 2**53 - 2}, [2]))",
            "[1,2]",
        ),
        (
            "JSON.stringify(Array.prototype.concat.call(\
             {[Symbol.isConcatSpreadable]: true, length: 2**53 - 1}, \
             {[Symbol.isConcatSpreadable]: true, length: 2**53 - 1}))",
            "[]",
        ),
        (
            "(() => { function C() { return {}; } const a = []; \
             a.constructor = { [Symbol.species]: C }; \
             return JSON.stringify(a.concat(\
             {[Symbol.isConcatSpreadable]: true, length: 2**53 - 1}, [1])); })()",
            "{\"0\":1,\"length\":1}",
        ),
        (
            "(() => { const p = new Proxy(\
             {[Symbol.isConcatSpreadable]: true, length: 2**32 - 1}, \
             { has(t, k) { throw new Error('has:' + String(k)); } }); \
             try { Array.prototype.concat.call(p, [1]); return 'ok'; } \
             catch (e) { return e.message; } })()",
            "has:0",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
