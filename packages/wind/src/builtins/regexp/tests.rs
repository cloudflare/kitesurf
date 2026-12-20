// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::DefaultHost;
#[rustfmt::skip]
fn check(src: &str, expected: &str) { assert_eq!(crate::eval_fresh(src).expect(src), expected); }
#[rustfmt::skip]
fn eval(r: &mut Realm, src: &str) -> V { let mut host = DefaultHost; r.eval_value(src, &mut host).expect(src) }
#[rustfmt::skip]
fn text(vm: &Vm, value: V) -> String { vm.heap.strings.to_rust_string_lossy(value.as_string().expect("string")) }
#[rustfmt::skip]
fn item(vm: &Vm, value: V, index: u32) -> V { let id = value.as_object().expect("array"); vm.heap.elements.get_elem(vm.heap.elements_of(id).expect("elements"), index).expect("item") }
#[rustfmt::skip]
fn parts(vm: &Vm, value: V) -> String { let id = value.as_object().expect("array"); let len = vm.heap.elements.len(vm.heap.elements_of(id).expect("elements")); (0..len).map(|i| text(vm, item(vm, value, i))).collect::<Vec<_>>().join("|") }
#[test]
#[rustfmt::skip]
fn exec_test_and_last_index() {
    check("var s='a1 b22';var r=/([a-z])(\\d+)/g;var m1=r.exec(s);var a1=r.lastIndex;var m2=r.exec(s);var a2=r.lastIndex;var miss=r.exec(s);var a3=r.lastIndex;[m1[0],m1[1],m1[2],m1.index,m1.input,a1,m2[0],a2,miss===null,a3].join('|')", "a1|a|1|0|a1 b22|2|b22|6|true|0");
    check("var y=/a/y;y.lastIndex=1;var hit=y.exec('ba');var after=y.lastIndex;var fail=y.exec('ba');var t=/b/g;var first=t.test('abc');var l1=t.lastIndex;var second=t.test('abc');var l2=t.lastIndex;[hit[0],hit.index,after,fail===null,y.lastIndex,first,l1,second,l2].join('|')", "a|1|2|true|0|true|2|false|0");
}
#[test]
#[rustfmt::skip]
fn named_groups_indices_and_accessors() {
    check("var m=/(?<year>\\d{4})-(?<month>\\d{2})/.exec('on 2026-12!');var d=/(?<x>a)(b)?/d.exec('a');var idx=d.indices;[m[0],m[1],m[2],m.groups.year,m.groups.month,m.groups.missing===undefined,m.index,m.input,idx[0][0],idx[0][1],idx[1][0],idx[1][1],idx[2]===undefined,idx.groups.x[0],idx.groups.x[1],idx.groups.y===undefined].join('|')", "2026-12|2026|12|2026|12|true|3|on 2026-12!|0|1|0|1|true|0|1|true");
    let mut r = Realm::new().expect("realm");
    let groups = eval(&mut r, "var g=/(?<x>a)/.exec('a').groups;g");
    assert_eq!(r.vm.heap.header(groups.as_object().expect("groups")).proto, None);
    check("var r=new RegExp('a/b','dgimsuy');[r.source,r.flags,r.global,r.ignoreCase,r.multiline,r.dotAll,r.sticky,r.unicode,r.unicodeSets,r.hasIndices,r.lastIndex,RegExp.prototype.source,RegExp.prototype.flags,RegExp.prototype.global===undefined,RegExp.prototype.toString.call(RegExp.prototype)].join('|')", "a\\/b|dgimsuy|true|true|true|true|true|true|false|true|0|(?:)||true|/(?:)/");
}
#[test]
#[rustfmt::skip]
fn constructor_escape_and_to_string() {
    check("var r=/a/g;[RegExp(r)===r&&new RegExp(r)!==r&&new RegExp(r).flags==='g'&&RegExp(r,'i').flags==='i'&&new RegExp(/a/g,undefined).flags==='g'&&new RegExp('a','g').toString()==='/a/g'&&new RegExp('a','g').lastIndex===0,RegExp.escape('a-b.c'),RegExp.escape('The Quick Brown Fox'),RegExp.escape(' \\t\\n'),RegExp.escape('é😀_')].join('|')", "true|\\x61\\x2db\\.c|\\x54he\\x20Quick\\x20Brown\\x20Fox|\\x20\\t\\n|é😀_");
    check("var threw=false;try{RegExp.escape(1);}catch(e){threw=(e instanceof TypeError)&&e.message==='escape needs string';}var bad=false;try{new RegExp('(');}catch(e){bad=(e instanceof SyntaxError)&&e.message.length>0;}threw&&bad", "true");
}
#[test]
#[rustfmt::skip]
fn symbol_helpers_and_match_all() {
    let mut r = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let rx = eval(&mut r, "var r=/a(b)?/g;r"); let input = eval(&mut r, "var s='ab a';s"); let pairs = eval(&mut r, "var pairs='a1 b22';pairs");
    let matched = regexp_match(&mut r.vm, &mut host, rx, &[input]).expect("match");
    assert_eq!(text(&r.vm, item(&r.vm, matched, 0)), "ab"); assert_eq!(text(&r.vm, item(&r.vm, matched, 1)), "a");
    assert_eq!(regexp_search(&mut r.vm, &mut host, rx, &[input]).expect("search").as_i32(), Some(0));
    let plain = eval(&mut r, "var p=/z/;p");
    assert_eq!(regexp_search(&mut r.vm, &mut host, plain, &[input]).expect("search").as_i32(), Some(-1));
    let splitter = eval(&mut r, "var sp=/(b)?/;sp"); let split_input = eval(&mut r, "var t='abc';t");
    let out = regexp_split(&mut r.vm, &mut host, splitter, &[split_input]).expect("split"); assert_eq!(parts(&r.vm, out), "a|b|c");
    let sep = eval(&mut r, "var sep=/\\s*,\\s*/;sep"); let csv = eval(&mut r, "var csv=' a, b ,c';csv");
    let out = regexp_split(&mut r.vm, &mut host, sep, &[csv]).expect("split"); assert_eq!(parts(&r.vm, out), " a|b|c");
    let template = eval(&mut r, "var rep='<$2:$1:$&:$$>';rep");
    let out = regexp_replace(&mut r.vm, &mut host, rx, &[input, template]).expect("replace"); assert_eq!(text(&r.vm, out), "<$2:b:ab:$> <$2::a:$>");
    let digit_rx = eval(&mut r, "var dr=/(\\w)(\\d+)/g;dr"); let replacement = eval(&mut r, "var nr='<$2-$1-$&>';nr");
    let out = regexp_replace(&mut r.vm, &mut host, digit_rx, &[pairs, replacement]).expect("replace"); assert_eq!(text(&r.vm, out), "<1-a-a1> <22-b-b22>");
    let named_rx = eval(&mut r, "var nn=/(?<w>[a-z])(?<n>\\d+)/g;nn"); let named_template = eval(&mut r, "var nt='$<n>-$<w>-$<missing>';nt");
    let out = regexp_replace(&mut r.vm, &mut host, named_rx, &[pairs, named_template]).expect("replace"); assert_eq!(text(&r.vm, out), "1-a- 22-b-");
    let func_rx = eval(&mut r, "var fr=/(\\w+)-(\\w+)/g;fr"); let dash_input = eval(&mut r, "var ds='a-b c-d';ds");
    let func = eval(&mut r, "var f=function(w,x,y,o,s){return y+':'+x+':'+o+':'+s.length;};f");
    let out = regexp_replace(&mut r.vm, &mut host, func_rx, &[dash_input, func]).expect("replace"); assert_eq!(text(&r.vm, out), "b:a:0:7 d:c:4:7");
    let empty_rx = eval(&mut r, "var er=/(?:)/g;er"); let ab = eval(&mut r, "var ab='ab';ab"); let dash = eval(&mut r, "var dash='-';dash");
    let out = regexp_replace(&mut r.vm, &mut host, empty_rx, &[ab, dash]).expect("replace"); assert_eq!(text(&r.vm, out), "-a-b-");
    let iter = regexp_match_all(&mut r.vm, &mut host, rx, &[input]).expect("matchAll");
    let next = prop(&mut r.vm, &mut host, iter, "next").expect("next");
    let mut matches = Vec::new();
    loop {
        let step = r.vm.call_value(next, iter, &[], &mut host).expect("step");
        let done = prop(&mut r.vm, &mut host, step, "done").expect("done");
        if to_bool(&r.vm, done) { break; }
        let value = prop(&mut r.vm, &mut host, step, "value").expect("value");
        matches.push(text(&r.vm, item(&r.vm, value, 0)));
    }
    assert_eq!(matches, vec!["ab", "a"]);
}
#[test]
#[rustfmt::skip]
fn symbol_replace_custom_results_guard_slices() {
    check("var args;var r=/./;r.exec=function(){return [];};r[Symbol.replace]('foo',function(){args=arguments;});[args.length,args[0],args[1],args[2]].join('|')", "3|undefined|0|foo");
    check("var r=/./;r.exec=function(){return {length:4,index:0,3:{toString:function(){return 'toString value';}}}};r[Symbol.replace]('','foo[$3]bar')", "foo[toString value]bar");
    check("var r=/./;r.exec=function(){return {length:1,0:{toString:function(){return 'toString value';}},index:0}};r[Symbol.replace]('','foo[$&]bar')", "foo[toString value]bar");
    check("var r=/./;r.exec=function(){return {length:1,0:'longer than input',index:2}};r[Symbol.replace]('ab','')", "ab");
    check("var sr=RegExp.prototype[Symbol.replace];[sr.call(/(\\w)(\\d)/g,'x1y2','$2$1'),sr.call(/(?:)/g,'ab','-'),sr.call(/a/,'aa','<$&>'),sr.call(/b/,'abc','[$`|$&|$\\'|$$]')].join('|')", "1x2y|-a-b-|<a>a|a[a|b|c|$]c");
}
#[test]
#[rustfmt::skip]
fn boa_regexp_style_workload() {
    check("(function(){var text='id=10 name=alpha; id=20 name=beta; id=30 name=gamma';var itemRe=new RegExp('id=(\\\\d+)\\\\s+name=(\\\\w+)','g');var wordRe=new RegExp('^[a-z]+$');var count=0,sum=0,tags='';var m;while((m=itemRe.exec(text))!==null){count++;sum+=Number(m[1]);if(wordRe.test(m[2]))tags=tags+m[2].slice(0,1);if(m.index<0)sum=-1;}var dup=/(?<key>\\w+)=(\\d+)/d.exec('port=8080');return count+'|'+sum+'|'+tags+'|'+itemRe.lastIndex+'|'+dup.groups.key+'|'+dup.indices[2][0]+','+dup.indices[2][1]+'|'+wordRe.test('no')+'|'+dup.index;})()", "3|60|abg|0|port|5,9|true|0");
}
#[test]
#[rustfmt::skip]
fn duplicate_named_backrefs_and_sloppy_replacer_this() {
    check("[/(?:(?<x>a)|(?<x>b))\\k<x>/.exec('aa')[0],/(?:(?<x>a)|(?<x>b))\\k<x>/.exec('bb')[0],/(?:(?:(?<x>a)|(?<x>b))\\k<x>){2}/.exec('aabb')[2],/(?:(?:(?<x>a)|(?<x>b))\\k<x>){2}/.test('abab')].join('|')", "aa|bb|b|false");
    check("var s; /./[Symbol.replace]('x', function() { s = this; }); s === globalThis", "true");
    check("var s; /./[Symbol.replace]('x', function() { 'use strict'; s = this; }); s === undefined", "true");
}
#[test]
#[rustfmt::skip]
fn symbol_methods_installed_and_dispatch() {
    check("[Symbol.match, Symbol.matchAll, Symbol.replace, Symbol.search, Symbol.split].map(function(s) { return typeof RegExp.prototype[s]; }).join('|')", "function|function|function|function|function");
    check("var r = /a(b)?/g; var m = RegExp.prototype[Symbol.match].call(r, 'ab a'); [m.length, m[0], m[1]].join('|')", "2|ab|a");
    check("var r = /b/; [RegExp.prototype[Symbol.search].call(r, 'abc'), RegExp.prototype[Symbol.replace].call(r, 'abc', 'X')].join('|')", "1|aXc");
    check("var s = /[, ]+/; RegExp.prototype[Symbol.split].call(s, 'a, b c').join('|')", "a|b|c");
    check("var t = /a/g; var it = RegExp.prototype[Symbol.matchAll].call(t, 'aa'); var out = []; var step = it.next(); while (!step.done) { out.push(step.value[0]); step = it.next(); } out.join('|')", "a|a");
    check("var fn = function(m, d, o) { return d + ':' + o; }; RegExp.prototype[Symbol.replace].call(/(\\d+)/, 'x12', fn)", "x12:1");
    check("var d = Object.getOwnPropertyDescriptor(RegExp.prototype, Symbol.replace); [d.writable, d.enumerable, d.configurable, RegExp.prototype[Symbol.replace].name, RegExp.prototype[Symbol.replace].length].join('|')", "true|false|true|[Symbol.replace]|2");
    check("var d = Object.getOwnPropertyDescriptor(RegExp.prototype, Symbol.match); [d.writable, d.enumerable, d.configurable, RegExp.prototype[Symbol.match].name, RegExp.prototype[Symbol.match].length].join('|')", "true|false|true|[Symbol.match]|1");
}
