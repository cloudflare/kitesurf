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
