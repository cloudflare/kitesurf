// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for iterable protocol use and collection iterator prototypes.

use alloc::string::String;

fn eval_fresh_text(src: &str) -> String {
    crate::eval_fresh(src).unwrap_or_else(|error| panic!("eval failed for {src}: {error}"))
}

#[test]
fn collections_copy_plain_sources_and_keep_protocol_cases() {
    let cases: &[(&str, &str)] = &[
        (
            r#"[new Set([1,2,3]).size, new Set(['a','b','a']).size, new Map([[1,2],[3,4]]).get(3), new Map(new Map([['a',1]])).get('a'), [...new Set([1,2,1])].join(','), [...new Map([[1,2]])].map((p) => p.join(':')).join(',')].join('|')"#,
            "3|2|4|1|1,2|1:2",
        ),
        (
            r#"(function(){var log=[],o=Map.prototype.set;Map.prototype.set=function(k,v){log.push(k);return o.call(this,k,v)};var m=new Map(new Map([['a',1],['b',2]]));var a=new Map([['c',3]]);Map.prototype.set=o;var threw='';try{new Map([[1]])}catch(e){threw=e.name}return [log.join(','),m.size,a.get('c'),threw].join('|')})()"#,
            "a,b,a,b,c|2|3|",
        ),
        (
            r#"(function(){var calls=0,o=Array.prototype[Symbol.iterator];Array.prototype[Symbol.iterator]=function(){calls++;return o.call(this)};var s=new Set([1,2]);var m=new Map([[1,2]]);Array.prototype[Symbol.iterator]=o;return [s.size,m.size,calls].join('|')})()"#,
            "2|1|2",
        ),
        (
            r#"(function(){var o=Map.prototype[Symbol.iterator];Map.prototype[Symbol.iterator]=function(){return [['x',9]][Symbol.iterator]()};var m=new Map(new Map([['a',1]]));var c=new Map(new Map([['a',1]]));Map.prototype[Symbol.iterator]=o;return [m.get('x'),c.get('x')].join('|')})()"#,
            "9|9",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval_fresh_text(script), expected, "{script}");
    }
}

#[test]
fn iterable_protocol_uses_iterator_method_for_collection_consumers() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(function(){var o=Array.prototype[Symbol.iterator],n=0;Array.prototype[Symbol.iterator]=function(){n++;return o.call(this)};try{new Map([[1,2]]);new Set([1]);new WeakMap([[{},1]]);new WeakSet([{}]);Object.fromEntries([['a',1]]);Object.groupBy([1],function(){return 'x'});Map.groupBy([1],function(){return 'x'});return n}finally{Array.prototype[Symbol.iterator]=o}})()"#,
            "7",
        ),
        (
            r#"(function(){var o=String.prototype[Symbol.iterator],n=0;String.prototype[Symbol.iterator]=function(){n++;return o.call(this)};try{new Set('ab');Object.groupBy('a',function(){return 'k'});return n}finally{String.prototype[Symbol.iterator]=o}})()"#,
            "2",
        ),
        (
            r#"(function(){var o=Map.prototype[Symbol.iterator],n=0;Map.prototype[Symbol.iterator]=function(){n++;return o.call(this)};try{new Set(new Map([[1,2]]));Object.fromEntries(new Map([['a',1]]));return n}finally{Map.prototype[Symbol.iterator]=o}})()"#,
            "2",
        ),
        (
            r#"(function(){var t;Object.defineProperty(Number.prototype,Symbol.iterator,{value:function(){'use strict';t=typeof this;return {next:function(){return {done:true}}}},configurable:true});try{new Map(0);new Set(1);return t}finally{delete Number.prototype[Symbol.iterator]}})()"#,
            "number",
        ),
        (
            r#"(function(){var closed=0,o=Array.prototype[Symbol.iterator];Array.prototype[Symbol.iterator]=function(){return {next:function(){return {value:1,done:false}},return:function(){closed++;return {}}}};var A=Set.prototype.add;Set.prototype.add=function(){throw 'x'};try{try{new Set([1])}catch(e){if(e!=='x')return 'threw:'+e}return 'closed:'+closed}finally{Array.prototype[Symbol.iterator]=o;Set.prototype.add=A}})()"#,
            "closed:1",
        ),
        (
            r#"(function(){var closed=0,o=Array.prototype[Symbol.iterator];Array.prototype[Symbol.iterator]=function(){return {next:function(){return {value:[{},1],done:false}},return:function(){closed++;return {}}}};var S=Map.prototype.set;Map.prototype.set=function(){throw 'x'};try{try{new Map([[1,2]])}catch(e){if(e!=='x')return 'threw:'+e}return 'closed:'+closed}finally{Array.prototype[Symbol.iterator]=o;Map.prototype.set=S}})()"#,
            "closed:1",
        ),
        (
            r#"[new Set([1,2,1]).size, new Map([[1,2]]).get(1), Object.fromEntries(new Map([['a',1]])).a, [...new Set('aba')].join(''), Object.groupBy([1,2,3],function(x){return x%2?'odd':'even'}).odd.join(',')].join('|')"#,
            "2|2|1|ab|1,3",
        ),
        (
            r#"(function(){try{new Map(0);return 'none'}catch(e){return e.name}})()"#,
            "TypeError",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval_fresh_text(script), expected, "{script}");
    }
}

#[test]
fn weak_constructors_use_proto_methods_and_descriptors_are_fixed() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(function(){var n=0,o=WeakMap.prototype.set,k1={},k2={},self=[],r=[];WeakMap.prototype.set=function(k,v){n++;self.push(this);r.push([k,v]);return o.call(this,k,v)};var m=new WeakMap([[k1,42],[k2,43]]);WeakMap.prototype.set=o;return [n,r[0][0]===k1,r[0][1],self[0]===m,r[1][0]===k2,r[1][1],self[1]===m,m.get(k1),m.get(k2)].join('|')})()"#,
            "2|true|42|true|true|43|true|42|43",
        ),
        (
            r#"(function(){var a=[],o=WeakSet.prototype.add,s1=Symbol('a'),s2=Symbol('b');WeakSet.prototype.add=function(v){a.push(v);return o.call(this,v)};var w=new WeakSet([s1,s2,Symbol.hasInstance]);WeakSet.prototype.add=o;return [a.length,a[0]===s1,a[1]===s2,a[2]===Symbol.hasInstance,w.has(s1),w.has(s2),w.has(Symbol.hasInstance)].join('|')})()"#,
            "3|true|true|true|true|true|true",
        ),
        (
            r#"(function(){var closed=0,it={[Symbol.iterator]:function(){return {next:function(){return {value:[{},2],done:false}},return:function(){closed++;return {}}}}},o=WeakMap.prototype.set;WeakMap.prototype.set=function(){throw new RangeError('boom')};try{try{new WeakMap(it)}catch(e){if(e.name!=='RangeError')return 'bad:'+e}return [closed]}finally{WeakMap.prototype.set=o}})()"#,
            "1",
        ),
        (
            r#"(function(){var closed=0,it={[Symbol.iterator]:function(){return {next:function(){return {value:{},done:false}},return:function(){closed++;return {}}}}},o=WeakSet.prototype.add;WeakSet.prototype.add=function(){throw new RangeError('boom')};try{try{new WeakSet(it)}catch(e){if(e.name!=='RangeError')return 'bad:'+e}return [closed]}finally{WeakSet.prototype.add=o}})()"#,
            "1",
        ),
        (
            r#"['WeakMap','WeakSet','WeakRef','FinalizationRegistry'].map(function(n){var d=Object.getOwnPropertyDescriptor(globalThis[n],'prototype');return [d.writable,d.enumerable,d.configurable].join('')}).join('|')"#,
            "falsefalsefalse|falsefalsefalse|falsefalsefalse|falsefalsefalse",
        ),
        (
            r#"(function(){function d(p){var x=Object.getOwnPropertyDescriptor(p,Symbol.toStringTag);return [x.value,x.writable,x.enumerable,x.configurable].join('|')}return d(WeakRef.prototype)+';'+d(FinalizationRegistry.prototype)})()"#,
            "WeakRef|false|false|true;FinalizationRegistry|false|false|true",
        ),
        (
            r#"[String(new WeakMap().has({})), String(new WeakMap([[{},7]]).get([{},7])), Object.prototype.toString.call(new WeakMap()), Object.prototype.toString.call(new WeakSet()), Object.prototype.toString.call(new WeakRef({})), Object.prototype.toString.call(new FinalizationRegistry(function(){}))].join('|')"#,
            "false|undefined|[object WeakMap]|[object WeakSet]|[object WeakRef]|[object FinalizationRegistry]",
        ),
        (
            r#"(function(){var e=[];try{new WeakMap().set(1,2)}catch(x){e.push(x instanceof TypeError)}try{new WeakSet().add('x')}catch(x){e.push(x instanceof TypeError)}try{new WeakMap([[1,2]])}catch(x){e.push(x instanceof TypeError)}try{new WeakSet([Symbol.for('a')])}catch(x){e.push(x instanceof TypeError)}return e.join('|')})()"#,
            "true|true|true|true",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval_fresh_text(script), expected, "{script}");
    }
}

#[test]
fn collection_and_array_iterator_prototypes_have_tags_and_ancestry() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(function(){function d(o){var x=Object.getOwnPropertyDescriptor(Object.getPrototypeOf(o),Symbol.toStringTag);return [x.value,x.writable,x.enumerable,x.configurable].join('|')}return [d([].values()),d(new Map().entries()),d(new Set().values())].join(';')})()"#,
            "Array Iterator|false|false|true;Map Iterator|false|false|true;Set Iterator|false|false|true",
        ),
        (
            r#"[Object.getPrototypeOf([].values())[Symbol.toStringTag], Object.getPrototypeOf(new Map().entries())[Symbol.toStringTag], Object.getPrototypeOf(new Set().values())[Symbol.toStringTag]].join('|')"#,
            "Array Iterator|Map Iterator|Set Iterator",
        ),
        (
            r#"[Object.getPrototypeOf(Object.getPrototypeOf([].values()))===Iterator.prototype, Object.getPrototypeOf(Object.getPrototypeOf(new Map().entries()))===Iterator.prototype, Object.getPrototypeOf(Object.getPrototypeOf(new Set().values()))===Iterator.prototype].join('|')"#,
            "true|true|true",
        ),
        (
            r#"[Object.prototype.toString.call([].values()), Object.prototype.toString.call(new Map().entries()), Object.prototype.toString.call(new Set().values())].join('|')"#,
            "[object Array Iterator]|[object Map Iterator]|[object Set Iterator]",
        ),
        (
            r#"(function(){var a=Object.getPrototypeOf([].values());Object.defineProperty(a,Symbol.toStringTag,{configurable:true,value:null});var r1=Object.prototype.toString.call([].values());delete a[Symbol.toStringTag];return r1+'|'+Object.prototype.toString.call([].values())})()"#,
            "[object Object]|[object Iterator]",
        ),
        (
            r#"(function(){var m=Object.getPrototypeOf(new Map().entries());Object.defineProperty(m,Symbol.toStringTag,{configurable:true,get:function(){return new String('x')}});var r1=Object.prototype.toString.call(new Map().entries());delete m[Symbol.toStringTag];return r1+'|'+Object.prototype.toString.call(new Map().entries())})()"#,
            "[object Object]|[object Iterator]",
        ),
        (
            r#"(function(){var m=Object.getPrototypeOf(new Map().entries()),s=Object.getPrototypeOf(new Set().values());return [Reflect.ownKeys(m).map(String).join(','),Reflect.ownKeys(s).map(String).join(','),typeof m[Symbol.iterator],m[Symbol.iterator]()===m,typeof s[Symbol.iterator],s[Symbol.iterator]()===s].join('|')})()"#,
            "next,Symbol(Symbol.toStringTag)|next,Symbol(Symbol.toStringTag)|function|true|function|true",
        ),
        (
            r#"(function(){var it=[1,2].values(),out=[];for(var v of it)out.push(v);return [out.join(','),[...new Map([[1,2]]).entries()][0].join(':'),[...new Set([3])].join('')].join('|')})()"#,
            "1,2|1:2|3",
        ),
        (
            r#"[[].values()[Symbol.toStringTag], new Map().entries()[Symbol.toStringTag], new Set().values()[Symbol.toStringTag]].join('|')+'|'+[1,2].values().map(function(x){return x*2}).toArray().join(',')"#,
            "Array Iterator|Map Iterator|Set Iterator|2,4",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval_fresh_text(script), expected, "{script}");
    }
}

#[test]
fn collection_iterators_keep_their_state_to_themselves() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(function(){var next=new Map().entries().next,stale={a:new Map([[1,2]]),b:0,c:1};delete stale.c;stale.d=1;delete stale.a;return [{},stale,new Set([1]).values(),new Map(),[].values(),1,null].map(function(v){try{next.call(v);return 'ran'}catch(e){return e.name}}).join()})()"#,
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
        ),
        (
            r#"(function(){var it=new Map([[1,2],[3,4]]).entries();it.a=5;it.b=6;delete it.a;Object.defineProperty(it,'c',{value:7});var first=it.next().value.join(':');return [first,it.next().value.join(':'),it.next().done,it.b,it.c,Object.keys(it)].join()})()"#,
            "1:2,3:4,true,6,7,b",
        ),
        (
            r#"(function(){var it=Object.freeze(new Set([1,2]).values());it.next();return [it.next().value,it.next().done,Object.isFrozen(it)].join()})()"#,
            "2,true,true",
        ),
        (
            r#"(function(){var M=Map;Map=null;var m=new M([['a',1]]);var out=[...m.keys(),...m,...m.values()].join('|');Map=M;return out})()"#,
            "a|a,1|1",
        ),
        (
            r#"(function(){var m=new Map([['a',1],['b',2]]);var copy=new Map(m);m.delete('a');return [copy.size,JSON.stringify(Object.fromEntries(copy)),[...new Set(copy.values())].join('')].join()})()"#,
            r#"2,{"a":1,"b":2},12"#,
        ),
        (
            r#"(function(){var m=new Map([[1,'x']]),n=0;for(var [k,v] of m){if(n++<3)m.set(k+1,v+k)}return [...m].join(';')})()"#,
            "1,x;2,x1;3,x12;4,x123",
        ),
        (
            r#"(function(){var pairs=[...new Map([[1,2]])],again=[...new Set([1]).entries()];pairs[0].push(9);return pairs.concat(again).join(';')})()"#,
            "1,2,9;1,1",
        ),
        (
            r#"(function(){var proto=Object.getPrototypeOf(new Map().entries()),next=proto.next,calls=0;proto.next=function(){calls++;return next.call(this)};var size=[...new Map([[1,2]])].length+new Map(new Map([[3,4]])).size;proto.next=next;return size+','+calls})()"#,
            "2,4",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval_fresh_text(script), expected, "{script}");
    }
}

#[test]
fn set_and_map_constructors_respect_overrides_subclasses_and_holes() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(function(){var log=[],o=Set.prototype.add;Set.prototype.add=function(v){log.push(v);return o.call(this,v)};var first=new Set([10,20]);Set.prototype.add=o;var gCalls=0;Object.defineProperty(Set.prototype,'add',{configurable:true,get:function(){gCalls++;return o}});var second=new Set([30]);delete Set.prototype.add;Set.prototype.add=o;Set.prototype.add=42;var threw='';try{new Set([1])}catch(e){threw=e.name}var empty=new Set().size===0&&new Set(null).size===0;Set.prototype.add=o;return [log.join(','),first.size,gCalls,empty,threw,second.has(30)].join('|')})()"#,
            "10,20|2|1|true|TypeError|true",
        ),
        (
            r#"(function(){var log=[],o=Map.prototype.set;Map.prototype.set=function(k,v){log.push(k+':'+v);return o.call(this,k,v)};var first=new Map([['a',1],['b',2]]);Map.prototype.set=o;class SubMap extends Map{set(k,v){return super.set(k,v*10)}}var sub=new SubMap([['x',3]]);var emptySub=new SubMap();Map.prototype.set=null;var threw='';try{new Map([['a',1]])}catch(e){threw=e.name}var empty=new Map().size===0&&new Map(undefined).size===0;Map.prototype.set=o;return [log.join(','),first.size,sub.get('x'),sub instanceof SubMap,emptySub instanceof SubMap&&emptySub.size===0,threw,empty].join('|')})()"#,
            "a:1,b:2|2|30|true|true|TypeError|true",
        ),
        (
            r#"(function(){var hits=0;Object.defineProperty(Array.prototype,1,{configurable:true,get:function(){hits++;return 99}});var s=new Set([1,,3]);var m=new Map([[1,2],[3,,]]);delete Array.prototype[1];var listed=[...s].join(',');var pHits=0;var proxy=new Proxy(Set.prototype,{get:function(target,key){if(key==='add')pHits++;return target[key]}});var nt=function(){};nt.prototype=proxy;var rs=Reflect.construct(Set,[[7]],nt);return [listed,m.size,m.get(3),hits,pHits,rs.has(7)].join('|')})()"#,
            "1,99,3|2|99|2|1|true",
        ),
        (
            r#"(function(){var sum=0;for(var x of [1,2,3])sum+=x;var calls=0,o=Array.prototype[Symbol.iterator];Array.prototype[Symbol.iterator]=function(){calls++;return o.call(this)};var first=new Set([4,5]);Array.prototype[Symbol.iterator]=o;var second=new Set([6,7]);return [sum,calls,first.size,second.size].join('|')})()"#,
            "6|1|2|2",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval_fresh_text(script), expected, "{script}");
    }
}

#[test]
fn bulk_map_and_set_constructors_handle_tombstones_duplicates_and_growth() {
    let script = r#"(function(){
        var pairs12=[];
        for(var i=0;i<12;i++)pairs12.push(['k'+i,i]);
        pairs12.push(['k2',99],[-0,'z'],[0,'z2']);
        var m12=new Map(pairs12);
        var keys12=[...m12.keys()].join(',');
        var order0=Object.is([...m12.keys()][12],0);
        var src=new Map();
        for(var j=0;j<12;j++)src.set('a'+j,j);
        src.delete('a0');src.delete('a5');src.set('a5',555);
        var copy=new Map(src);
        var copyKeys=[...copy.keys()].join(',');
        var bigPairs=new Map(Array.from({length:20},function(_,i){return ['b'+i,{n:i}]}));
        var bigCopy=new Map(bigPairs);
        var s6=new Set([1,2,3,4,5,6]);
        var s11=new Set([1,2,3,4,5,6,2,-0,0,NaN,NaN]);
        var s20=new Set(Array.from({length:20},function(_,i){return 's'+i}));
        return [
            m12.size,m12.get('k2'),m12.get(0),order0,keys12,
            copy.size,copyKeys,copy.get('a5'),copy.has('a0'),
            bigPairs.size,bigCopy.size,bigPairs.get('b19').n,
            bigCopy.get('b0').n,bigCopy.get('b19').n,
            s6.size+':'+[...s6].join(','),s11.size,
            s20.size,s20.has('s0'),s20.has('s19')
        ].join('|');
    })()"#;
    let expected = concat!(
        "13|99|z2|true|k0,k1,k2,k3,k4,k5,k6,k7,k8,k9,k10,k11,0|",
        "11|a1,a2,a3,a4,a6,a7,a8,a9,a10,a11,a5|555|false|",
        "20|20|19|0|19|6:1,2,3,4,5,6|8|20|true|true"
    );
    assert_eq!(&eval_fresh_text(script), expected, "{script}");
}

#[test]
fn new_map_and_set_from_inline_arrays_and_fallbacks() {
    let script = r#"(function(){
        var m1 = new Map([['a', 1], ['b', 2]]);
        var list = ['x', 'y', 'z', 'w'];
        var m2 = new Map(list.map(function(v, i){ return [v, i]; }));
        var m3 = new Map([...m2].filter(function(p){ return p[1] & 1; }));
        var hits = 0;
        Object.defineProperty(Array.prototype, 1, {
            configurable: true,
            get: function(){ hits++; return 77; }
        });
        var mHole = new Map([['a', ,]]);
        var mShort = new Map([['a']]);
        var sHole = new Set([1, , 3]);
        delete Array.prototype[1];
        var badErr = 'none';
        try { new Map([1]); } catch (e) { badErr = e.name; }
        var s1 = new Set([1, -0, 0, 2]);
        var s1Zero = Object.is([...s1][1], 0);
        return [
            m1.size + ':' + m1.get('a') + ',' + m1.get('b'),
            m2.size + ':' + m2.get('x') + ',' + m2.get('w'),
            m3.size + ':' + [...m3.keys()].join(','),
            mHole.get('a'),
            mShort.get('a'),
            [...sHole].join(','),
            hits,
            badErr,
            s1.size + ':' + [...s1].join(',') + ':' + s1Zero
        ].join('|');
    })()"#;
    assert_eq!(
        &eval_fresh_text(script),
        "2:1,2|4:0,3|2:y,w|77|77|1,77,3|3|TypeError|3:1,0,2:true"
    );
}
