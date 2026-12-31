// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::{String, ToString};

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
fn map_constructs_species_and_maps_past_the_old_cap() {
    let rows: &[(&str, &str)] = &[
        (
            "var proxy = new Proxy([], { get(t, property) { if (property === \"length\") return Infinity; function fake(length) { throw new Error(\"invoked:\" + length) } fake[Symbol.species] = fake; return fake } }); try { Array.prototype.map.call(proxy, function(){}) } catch (e) { e.message }",
            "invoked:9007199254740991",
        ),
        (
            "Array.prototype.map.call({ length: 1048577, 0: 7 }, function(x){ return x }).length",
            "1048577",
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
fn flat_and_flat_map_build_results_up_to_the_array_result_cap() {
    let flat = "var a = new Array(600000).fill(1); [a, a].flat().length";
    assert_eq!(eval(flat), "1200000");
    let mapped = "var a = new Array(600000).fill(1); \
                  [a, a].flatMap(function (x) { return x; }).length";
    assert_eq!(eval(mapped), "1200000");
    assert_eq!(eval("[[1, 2], [3, [4]]].flat().join()"), "1,2,3,4");
    assert_eq!(
        eval("[1, 2].flatMap(function (x) { return [x, x]; }).join()"),
        "1,1,2,2"
    );
}

#[test]
fn map_keeps_mapped_values_rooted_across_species_define_property() {
    let source = "var source = [1, 2, 3]; \
        function Species(len) { return new Proxy(new Array(len), { \
            defineProperty: function (t, k, d) { \
                for (var i = 0; i < 5000; i++) { ({ a: {}, b: 'x' + i }); } \
                return Reflect.defineProperty(t, k, d); } }); } \
        source.constructor = { [Symbol.species]: Species }; \
        var mapped = source.map(function (x) { return { v: x }; }); \
        [mapped[0].v, mapped[1].v, mapped[2].v, mapped.length].join(',')";
    assert_eq!(eval(source), "1,2,3,3");
}

#[test]
fn flat_accepts_deep_nesting_and_rejects_cycles() {
    let deep = "var a = 1; for (var i = 0; i < 1000; i++) a = [a]; \
                String(a.flat(Infinity))";
    assert_eq!(eval(deep), "1");
    let cyclic = "var c = []; c[0] = c; \
                  try { c.flat(Infinity); 'none' } catch (e) { e.name }";
    assert_eq!(eval(cyclic), "RangeError");
}

#[test]
fn page_cannot_shadow_the_cold_array_prelude_implementation() {
    let control = r#"
        globalThis["\0ks_array_cold_impl_control"] = function (magic, self, a, b) {
            return "hijacked:" + magic;
        };
        String([1, 2, 3].with(0, 9))
    "#;
    assert_eq!(eval(control), "9,2,3");
    let hijack = r#"
        globalThis["\0ks_array_cold_impl"] = function (magic, self, a, b) {
            return "hijacked:" + magic;
        };
        String([1, 2, 3].with(0, 9))
    "#;
    assert_eq!(eval(hijack), "9,2,3");
}

#[test]
fn huge_array_like_lengths_throw_before_elements_or_callbacks() {
    let rows: &[(&str, &str)] = &[
        (
            "var flag=false,o={length:9007199254740991};Object.defineProperty(o,'0',{get:function(){flag=true;return 1}});var cb=function(){flag=true};try{Array.prototype.map.call(o,cb);'none'}catch(e){e.name+'|'+e.message+'|'+flag}",
            "RangeError|Invalid array length|false",
        ),
        (
            "var flag=false,o={length:9007199254740991};Object.defineProperty(o,'0',{get:function(){flag=true;return 1}});try{Array.prototype.slice.call(o,0);'none'}catch(e){e.name+'|'+e.message+'|'+flag}",
            "RangeError|Invalid array length|false",
        ),
        (
            "var flag=false,o={length:9007199254740991};Object.defineProperty(o,'0',{get:function(){flag=true;return 1}});try{Array.prototype.toSorted.call(o);'none'}catch(e){e.name+'|'+e.message+'|'+flag}",
            "RangeError|Invalid array length|false",
        ),
        (
            "Array.prototype.map.call({0:2,length:1},function(x){return x+1}).join()+'|'+Array.prototype.slice.call({0:2,length:1}).join()+'|'+Array.prototype.toSorted.call({0:2,1:1,length:2}).join()",
            "3|2|1,2",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn flat_map_species_target_does_not_keep_a_copy() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var src = new Array(100000).fill('x'); src.constructor = { [Symbol.species]: function() { return new Proxy({}, { defineProperty: function() { throw new Error('stop') } }) } };")
        .expect("setup");
    let before = engine.realm().vm.heap.live_bytes();
    let error = engine
        .eval_script("src.flatMap(function(x){ return x })")
        .expect_err("species target must throw");
    assert!(error.to_string().contains("stop"), "{error}");
    // The collected values lived in a rooted array that is garbage once the throw unwinds.
    let mut host = crate::DefaultHost;
    engine.realm_mut().vm.collect_garbage(&mut host);
    let after = engine.realm().vm.heap.live_bytes();
    let grew = after.saturating_sub(before);
    assert!(grew < 256 * 1024, "flatMap kept {grew} bytes");
}

#[test]
fn map_claimed_length_does_not_preallocate() {
    let source = "(() => { const p = new Proxy({length: 4294967295}, { has(){ throw new Error('stop') } }); try { Array.prototype.map.call(p, function(){}); return 'ok' } catch(e) { return e.message } })()";
    assert_eq!(eval(source), "stop");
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

#[test]
fn flat_species_define_trap_collection_keeps_values() {
    let source = "(function(){
        var src = [];
        for (var i = 0; i < 64; i++) {
            (function(i){ Object.defineProperty(src, i, { configurable: true, get: function(){ return [{ i: i }, 's' + i]; } }); })(i);
        }
        src.constructor = { [Symbol.species]: function(){ return new Proxy({}, { defineProperty: function(t, k, d){ var junk = { j: k }; junk.s = 'x' + k; t[k] = d.value; return true; } }); } };
        var r = Array.prototype.flat.call(src);
        var ok = 0;
        for (var i = 0; i < 64; i++) {
            var o = r[2 * i];
            if (o && o.i === i && r[2 * i + 1] === 's' + i) ok++;
        }
        return String(ok);
    })()";
    assert_eq!(eval(source), "64");
}

#[test]
fn flat_map_species_define_trap_collection_keeps_values() {
    let source = "(function(){
        var src = new Array(64);
        for (var i = 0; i < 64; i++) src[i] = i;
        src.constructor = { [Symbol.species]: function(){ return new Proxy({}, { defineProperty: function(t, k, d){ var junk = { j: k }; junk.s = 'x' + k; t[k] = d.value; return true; } }); } };
        var r = src.flatMap(function(x){ return [{ i: x }, 's' + x]; });
        var ok = 0;
        for (var i = 0; i < 64; i++) {
            var o = r[2 * i];
            if (o && o.i === i && r[2 * i + 1] === 's' + i) ok++;
        }
        return String(ok);
    })()";
    assert_eq!(eval(source), "64");
}

#[test]
fn array_flat_and_flat_map_fast_paths_gc_and_zero_calls() {
    let source = r#"(function() {
        const nested = [[1, 2], [3, 4, 5], [], [6]];
        const fDef = nested.flat().join();
        const f0 = nested.flat(0).length;
        const f1 = nested.flat(1).join();
        const f2 = [1, [2, [3, [4]]]].flat(2).join();
        const fInf = [1, [2, [3, [4]]]].flat(Infinity).join();
        const fNeg = nested.flat(-1).length;
        const fUndef = nested.flat(undefined).join();
        const tiny = [0, 1, 2, 4, 8, 16].map((n) => {
            const arr = [];
            for (let i = 0; i < n; i++) arr.push([i]);
            return arr.flat().length;
        }).join(',');
        const mixed = [[1, 2], 'a', { x: 1 }, [3.5, true]].flat().map((v) =>
            typeof v === 'object' ? v.x : v
        ).join();
        const holesClean = [[1, , 2], , [3]].flat().join();
        Array.prototype[0] = 'P0';
        const holesProto = [[, 2], [3]].flat().join();
        delete Array.prototype[0];
        const proxInner = [new Proxy([7, 8], {})].flat().join();
        const rev = Proxy.revocable([1], {});
        rev.revoke();
        let revFlatErr = '';
        try { [rev.proxy].flat(); } catch (e) { revFlatErr = e.name; }
        const cyc = []; cyc[0] = cyc;
        const cycRes = cyc.flat(1)[0] === cyc;
        class Sub extends Array {}
        const sp = [[1, 2], [3]];
        sp.constructor = { [Symbol.species]: Sub };
        const fSpecies = sp.flat() instanceof Sub;
        const origFlat = Array.prototype.flat;
        Array.prototype.flat = function() { return 'patched-f'; };
        const fPatched = nested.flat();
        Array.prototype.flat = origFlat;

        const fmInl = nested.flatMap((x) => x).join();
        const arenaSrc = [[1, 2], [3, 4], [5], [6, 7], [8]];
        const fmArena = arenaSrc.flatMap((x) => x).join();
        const fmMix = [0, 1, 2, 3, 4].flatMap((i) =>
            i === 0 ? [1, 2] : i === 1 ? [] : i === 2 ? 's' : i === 3 ? { k: 9 } : [10, 11, 12, 13, 14]
        ).map((v) => typeof v === 'object' ? v.k : v).join();
        const fmHoleClean = [0, 1].flatMap((i) => i === 0 ? [1, , 2] : [3]).join();
        Array.prototype[1] = 'P1';
        const fmHoleProto = [0].flatMap(() => [1, , 2]).join();
        delete Array.prototype[1];
        const fmProx = [0].flatMap(() => new Proxy([4, 5], {})).join();
        let revFmErr = '';
        try { [0].flatMap(() => rev.proxy); } catch (e) { revFmErr = e.name; }
        let throwFm = '';
        try {
            [1, 2, 3].flatMap((x) => { if (x === 2) throw new RangeError('boom'); return [x]; });
        } catch (e) { throwFm = e.name; }
        const mut = [1, 2, 3, 4, 5];
        const fmMut = mut.flatMap((x, i, arr) => { if (i === 1) arr.length = 2; return [x]; }).join();
        const fmThis = [1, 2].flatMap(function(x) { return [x + this.b]; }, { b: 10 }).join();
        const fmSp = [1, 2];
        fmSp.constructor = { [Symbol.species]: Sub };
        const fmSpecies = fmSp.flatMap((x) => [x]) instanceof Sub;
        const origFm = Array.prototype.flatMap;
        Array.prototype.flatMap = function() { return 'patched-fm'; };
        const fmPatched = nested.flatMap((x) => x);
        Array.prototype.flatMap = origFm;
        return [
            fDef, f0, f1, f2, fInf, fNeg, fUndef, tiny, mixed,
            holesClean, holesProto, proxInner, revFlatErr, cycRes, fSpecies, fPatched,
            fmInl, fmArena, fmMix, fmHoleClean, fmHoleProto, fmProx, revFmErr,
            throwFm, fmMut, fmThis, fmSpecies, fmPatched,
        ].join('|');
    })()"#;
    assert_eq!(
        eval(source),
        "1,2,3,4,5,6|4|1,2,3,4,5,6|1,2,3,4|1,2,3,4|4|1,2,3,4,5,6|0,1,2,4,8,16|\
         1,2,a,1,3.5,true|1,2,3|P0,2,3|7,8|TypeError|true|true|patched-f|\
         1,2,3,4,5,6|1,2,3,4,5,6,7,8|1,2,s,9,10,11,12,13,14|1,2,3|1,P1,2|4,5|TypeError|\
         RangeError|1,2|11,12|true|patched-fm"
    );

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var gFlat = [[{ a: 1 }, 'x'], [{ a: 2 }, 'y']].flat(); \
             var gFm = [1, 2, 3, 4, 5].flatMap((i) => [{ a: i }, 's' + i]);",
        )
        .expect("gc setup");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(
                "gFlat.map(v => typeof v === 'object' ? v.a : v).join() + '|' + \
                 gFm.map(v => typeof v === 'object' ? v.a : v).join()"
            )
            .expect("gc check"),
        "1,x,2,y|1,s1,2,s2,3,s3,4,s4,5,s5"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);

    engine
        .eval_script(
            "var bigNested = []; for (var i = 0; i < 400; i++) bigNested.push([i, i + 1]);",
        )
        .expect("fuel setup");
    engine.realm_mut().vm.reset_fuel(1);
    let err = engine.eval_script("bigNested.flat()").unwrap_err();
    assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(engine.realm().vm.fuel, 0);

    if !cfg!(feature = "gc_zeal") {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("var nested = [[1, 2], [3, 4, 5], [], [6]]; const id = (x) => x;")
            .expect("loop setup");
        let before = crate::counters::total(crate::counters::Event::BuiltinCall);
        let sum = engine
            .eval_script(
                "(function() { let s = 0; for (let i = 0; i < 30; i++) { \
                 s += nested.flat().length + nested.flatMap(id).length; \
                 } return s; })()",
            )
            .expect("loop");
        assert_eq!(sum, "360");
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    }
}
