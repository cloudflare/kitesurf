// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

use crate::DefaultHost;
use crate::realm::Realm;

mod budget;
mod compile;
mod deep_alternation;
mod differential;
mod empty_rounds;
mod fold;
mod legacy_case;
mod protocol;
mod scratch;
mod search;
mod start_scan;

#[rustfmt::skip]
fn check(src: &str, expected: &str) { assert_eq!(crate::eval_fresh(src).expect(src), expected, "{src}"); }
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
fn replace_rejects_lengths_past_the_cap() {
    for source in [
        r#""1".repeat(1 << 20).replace(/(.+)/g, "$1".repeat(1 << 15))"#,
        r#""1".repeat(1 << 20).replace(/(.+)/g, "$&".repeat(1 << 15))"#,
        r#""1".repeat(1 << 20).replace(/(?<name>.+)/g, "$<name>".repeat(1 << 15))"#,
        r#""1".repeat(1 << 20).replaceAll(/(.+)/g, "$1".repeat(1 << 15))"#,
    ] {
        let wrapped = format!("(function(){{try{{{source};return 'no error'}}catch(e){{return (e instanceof RangeError)+'|'+e.message}}}})()");
        check(&wrapped, "true|Invalid string length");
    }
    check(r#"["abab".replace(/(a)(b)/g, "$2$1$$$&"), "a-b".replace(/(?<l>a)-(?<r>b)/, "$<r>-$<l>")].join("|")"#, "ba$abba$ab|b-a");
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
#[test]
#[rustfmt::skip]
fn last_index_property_storage_and_recompilation() {
    check("var d=Object.getOwnPropertyDescriptor(/a/,'lastIndex');[/a/.lastIndex,'lastIndex' in /a/,d.value,d.writable,d.enumerable,d.configurable].join('|')", "0|true|0|true|false|false");
    check("var r=/a/g;[r.lastIndex,Object.getOwnPropertyDescriptor(r,'lastIndex').enumerable,Object.getOwnPropertyDescriptor(r,'lastIndex').configurable].join()", "0,false,false");
    check("var r=/a/;r.lastIndex=5;var d=Object.getOwnPropertyDescriptor(r,'lastIndex');[r.lastIndex,d.writable,d.enumerable,d.configurable].join()", "5,true,false,false");
    check("var r=/a/;r.exec('a').length+':'+r.lastIndex", "1:0");
    check("var r=new RegExp('a','y');r.lastIndex={valueOf(){r.compile('a','');r.lastIndex=9000;return 0}};r[Symbol.match]('a');r.lastIndex", "9000");
    check("var r=new RegExp('a','y');r.lastIndex={valueOf(){r.compile('a','');r.lastIndex=9001;return 0}};r[Symbol.replace]('a','');r.lastIndex", "9001");
    check("var log='';var re={get flags(){log+='g';return 'g'},set lastIndex(v){log+='s'},get exec(){log+='e';return function(){return null}}};RegExp.prototype[Symbol.replace].call(re,'a','b');log", "gse");
}
#[test]
#[rustfmt::skip]
fn unicode_pattern_decoding_surrogates_and_case_folding() {
    check(r#"JSON.stringify(/[\uD83D\uDC38]/u.exec("\u{1F438}"))"#, r#"["🐸"]"#);
    check(r#"eval("/[\\uD83D\\uDC38]/u").test("\u{1F438}")"#, "true");
    check(r#"new RegExp("\\uD83D\\uDC38","u").test("\u{1F438}")"#, "true");
    check(r#"eval("/[\\\\uD83D" + String.fromCharCode(0xDC38) + "]/u").test("\u{1F438}")"#, "false");
    check(r#"JSON.stringify(/\uD83D\uDC38?/u.exec("\uD83D"))"#, r#"[""]"#);
    check(r#"/\uD83D\uDC38+/u.exec("\uD83D") === null"#, "true");
    check(r#"/\u{10FFFF}/u.test("\u{10FFFF}")"#, "true");
    check(r#"new RegExp("\\u{" + "0".repeat(100000) + "1234}","u").test("\u{1234}")"#, "true");
    check(r#"/(\u0178)/i.test("\xFF") + "/" + /(\u0178)/u.test("\xFF") + "/" + /(\u0178)/ui.test("\xFF")"#, "true/false/true");
    check(r#"/(\u017F)/iu.test("s") + "/" + /(k)/iu.test("\u212A")"#, "true/true");
    check(r#"new RegExp("(?<a\\u0062>x)","").exec("x").groups.ab"#, "x");
    check(r#"/(k)/iu.test("\u212A")"#, "true");
    check(r#"new RegExp("(?<𝓑>brown)").exec("brown").groups["𝓑"]"#, "brown");
    check(r#"/(k)/i.test("\u212A")"#, "false");
}
#[test]
#[rustfmt::skip]
fn surrogates_do_not_collide_with_private_use_text() {
    check(r#"[/[\uD800-\uDFFF]/u.test("\uE012"), /\uD800/u.test("\uE000"), /^[\u{E000}-\u{10FFFF}]$/u.test("\uD800"), /[\uE000-\uF8FF]/u.test("\uD800"), /\uE800/i.test("\u017F"), /[\uE000-\uF8FF]/i.test("\u017F")].join("|")"#, "false|false|false|false|false|false");
    check(r#"[/^\uD800a$/u.test("\uD800a"), /^a\uD800b$/u.test("a\uD800b"), /^a\uD800$/u.test("a\uD800")].join("|")"#, "true|true|true");
    check(r#""\uE012a\uE013".replace(/[\uE000-\uF8FF]/g, "")"#, "a");
    check(r#"/^[^\uD800-\uDFFF]*$/u.test("hello")"#, "true");
    check(r#"/^[^\uD800-\uDFFF]*$/u.test("a\uD800b")"#, "false");
}
#[test]
#[rustfmt::skip]
fn source_escaping_and_tostring_constructor_order() {
    check(r#"JSON.stringify(/a\/b/.source)"#, r#""a\\/b""#);
    check(r#"JSON.stringify(new RegExp("\\\\").source)"#, r#""\\\\""#);
    check(r#"JSON.stringify(new RegExp("\\n").source)"#, r#""\\n""#);
    check(r#"RegExp.prototype.toString.call({get source(){return {toString(){return 'a'}}}, get flags(){return 'g'}})"#, "/a/g");
    check(r#"var log=''; RegExp.prototype.toString.call({get source(){log+='s,';return {toString(){log+='st,';return 'a'}}}, get flags(){log+='f,';return 'g'}}); log"#, "s,st,f,");
    check(r#"var log=''; var f={toString(){log+='flags,';return 'g'}}; var nt=Object.defineProperty(function(){}.bind(null),'prototype',{get(){log+='proto,';return RegExp.prototype}}); Reflect.construct(RegExp,[/a/,f],nt); log"#, "proto,flags,");
    check(r#"RegExp("\\\n").source === "\\n" && eval("/"+RegExp("\\\n").source+"/").source === "\\n""#, "true");
    check(r#"RegExp("\\[/\\]").source === "\\[\\/\\]""#, "true");
    check(r#"var re=/a/; Reflect.construct(RegExp,[re],Object.defineProperty(function(){}.bind(null),'prototype',{get(){re.compile('b');return RegExp.prototype}})).source"#, "a");
    check(r#"var log=''; var pat={get source(){log+='getsrc,';return {toString(){log+='str,';return 'x'}}},get flags(){log+='getflags,';return {toString(){log+='strf,';return 'g'}}}}; Object.defineProperty(pat,Symbol.match,{value:true}); Reflect.construct(RegExp,[pat],Object.defineProperty(function(){}.bind(null),'prototype',{get(){log+='proto,';return RegExp.prototype}})); log"#, "getsrc,getflags,proto,str,strf,");
    check(r#"var log=''; Reflect.construct(RegExp,[{toString(){log+='str,';return 'x'}},{toString(){log+='strf,';return 'g'}}],Object.defineProperty(function(){}.bind(null),'prototype',{get(){log+='proto,';return RegExp.prototype}})); log"#, "proto,str,strf,");
}
#[test]
#[rustfmt::skip]
fn compile_reinitializes_direct_instances_only() {
    check("[RegExp.prototype.compile.name,RegExp.prototype.compile.length,typeof RegExp.prototype.compile].join('|')", "compile|2|function");
    check("var d=Object.getOwnPropertyDescriptor(RegExp.prototype,'compile');[d.writable,d.enumerable,d.configurable].join('|')", "true|false|true");
    check("var r=/abc/gim;r.lastIndex=5;var out=r.compile('def','u');[out===r,r.source,r.flags,r.lastIndex,r.test('def')].join('|')", "true|def|u|0|true");
    check("var r=/a/;var p=/b/i;p.lastIndex=9;r.compile(p);[r.source,r.flags,p.lastIndex].join('|')", "b|i|9");
    check("var r=/abc/ig;try{r.compile('{','u')}catch(e){};try{r.compile('a','gg')}catch(e){};[r.source,r.flags,r.test('AbC')].join('|')", "abc|gi|true");
    check("var r=/a/;var ok=true;try{r.compile(r,'g')}catch(e){ok=false};ok", "false");
    check("var c=RegExp.prototype.compile;var ok=true;for(var v of [undefined,null,23,true,'x',{},[]]){try{c.call(v);ok=false}catch(e){if(!(e instanceof TypeError))ok=false}};ok", "true");
    check("class R extends RegExp{};var r=new R('a');var ok=false;try{r.compile('b')}catch(e){ok=e instanceof TypeError};ok", "true");
    check("var r=/initial/;Object.defineProperty(r,'lastIndex',{value:45,writable:false});var threw=false;try{r.compile(/updated/gi)}catch(e){threw=e instanceof TypeError};[threw,r.source,r.flags,r.lastIndex].join('|')", "true|updated|gi|45");
}
#[test]
#[rustfmt::skip]
fn legacy_static_accessors_track_matches() {
    check("var d=Object.getOwnPropertyDescriptor(RegExp,'$1');[typeof d.get,d.set===undefined,d.enumerable,d.configurable].join('|')", "function|true|false|true");
    check("var d=Object.getOwnPropertyDescriptor(RegExp,'input');var e=Object.getOwnPropertyDescriptor(RegExp,'$_');[typeof d.get,typeof d.set,d.enumerable,d.configurable,typeof e.get,typeof e.set].join('|')", "function|function|false|true|function|function");
    check("/(a)(b)?/.exec('xab');var a=[RegExp.input,RegExp.$_,RegExp.lastMatch,RegExp['$&'],RegExp.leftContext,RegExp['$`'],RegExp.rightContext,RegExp[\"$'\"],RegExp.lastParen,RegExp['$+'],RegExp.$1,RegExp.$2].join('|');/(a)(b)?/.exec('xa');[a,RegExp.lastMatch,RegExp.lastParen,RegExp.$1,RegExp.$2].join('#')", "xab|xab|ab|ab|x|x|||b|b|a|b#a##a#");
    check("var o=[];[[/(a)|(b)/,'a'],[/(a)|(b)/,'b'],[/(a)(b)?(c)?/,'ab'],[/a/,'a'],[/(?:(a)|b)*/,'ab'],[/(1)(2)(3)(4)(5)(6)(7)(8)(9)(x)/,'123456789x'],[/(a)(?!(b))/,'a']].forEach(function(c){c[0].exec(c[1]);o.push(RegExp.lastParen+RegExp['$+'])});o.join()", ",bb,,,,xx,");
    check("'a1b'.replace(/(a)|(1)|(b)/g,'');var last=RegExp.lastParen;'a1'.match(/(a)|(1)|(b)/g);last+'|'+RegExp['$+']", "b|");
    check("RegExp.input='abc';var a=[RegExp.input,RegExp.$_].join('|');RegExp.$_='xyz';[a,RegExp.input,RegExp.$_].join('#')", "abc|abc#xyz#xyz");
    check("var d=Object.getOwnPropertyDescriptor(RegExp,'$1');var threw=0;for(var v of [undefined,null,23,true,'x',{},/x/,RegExp.prototype]){try{d.get.call(v)}catch(e){if(e instanceof TypeError)threw++}}threw", "8");
    check("/(a)/.exec('a');var before=RegExp.lastMatch;var sub=new (class extends RegExp{})('b');sub.exec('b');RegExp.lastMatch===before&&before==='a'", "true");
}
#[test]
#[rustfmt::skip]
fn regexp_string_iterator_prototype_and_astral_group_names() {
    check("var p=Object.getPrototypeOf(/./[Symbol.matchAll](''));[typeof p.next,p.next.name,p.next.length,p[Symbol.toStringTag],Object.getPrototypeOf(p)===Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())),p.hasOwnProperty('next'),/./[Symbol.matchAll]('').hasOwnProperty('next')].join('|')", "function|next|0|RegExp String Iterator|true|true|false");
    check("var it=/./[Symbol.matchAll]('a');var o=Object.create(it);var ok=0,ok2=0;try{o.next()}catch(e){if(e instanceof TypeError)ok=1}try{Object.getPrototypeOf(it).next.call(null)}catch(e){if(e instanceof TypeError)ok2=1}[ok,ok2].join('|')", "1|1");
    check("var m=new RegExp('(?<𝑓𝑜𝑥>fox)(.*?)(\\\\k<𝑓𝑜𝑥>)').exec('fox and fox');[m.groups.𝑓𝑜𝑥,m[1],m[2],m[3]].join('|')", "fox|fox| and |fox");
}

const LOOPS: &str = crate::vm::FUEL_EXHAUSTED_MESSAGE;

fn fuel_for_units(units: u64) -> u64 {
    let step = crate::vm::REGEX_WORK_PER_STEP;
    assert!(step > 0);
    units.div_ceil(step)
}

#[test]
fn regexp_scan_and_failing_min_charge_fuel() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var a = 'a'.repeat(10000); var b = 'a'.repeat(4999);")
        .expect("setup");
    engine.realm_mut().vm.reset_fuel(fuel_for_units(500));
    let error = engine.eval_script("/a*/.test(a)").expect_err("scan fuel");
    assert_eq!(error.message, LOOPS);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(fuel_for_units(2000));
    assert_eq!(
        engine.eval_script("/a*/.test(a)").expect("scan enough"),
        "true"
    );
    engine.realm_mut().vm.reset_fuel(fuel_for_units(300));
    let error = engine
        .eval_script("/^a{5000}b/.test(b)")
        .expect_err("min fuel");
    assert_eq!(error.message, LOOPS);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(fuel_for_units(8000));
    assert_eq!(
        engine
            .eval_script("/^a{5000}b/.test(b)")
            .expect("min enough"),
        "false"
    );
}

#[test]
fn regexp_backref_length_charges_fuel() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var a = 'a'.repeat(400);")
        .expect("setup");
    engine.realm_mut().vm.reset_fuel(fuel_for_units(60));
    let error = engine
        .eval_script("/^((a{400}))\\1$/.test(a)")
        .expect_err("backref fuel");
    assert_eq!(error.message, LOOPS);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(fuel_for_units(600));
    assert_eq!(
        engine
            .eval_script("/^((a{400}))\\1$/.test(a)")
            .expect("backref enough"),
        "false"
    );
    let pattern = format!("/^(?:(?<x>{})|(?<x>b))\\k<x>$/.test(a)", "a".repeat(400));
    engine.realm_mut().vm.reset_fuel(fuel_for_units(410));
    let error = engine.eval_script(&pattern).expect_err("own backref fuel");
    assert_eq!(error.message, LOOPS);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(fuel_for_units(1200));
    assert_eq!(
        engine.eval_script(&pattern).expect("own backref enough"),
        "false"
    );
}

#[test]
fn catastrophic_patterns_exhaust_fuel_promptly() {
    for source in [
        "/(a*)*$/.test('a'.repeat(5000)+'!')",
        "/(?:a|a)*$/.test('a'.repeat(22)+'!')",
        "/(a+)+b/.test('a'.repeat(30)+'!')",
        "/^(?:(?<x>a)|(?<x>a))*\\k<x>$/.test('a'.repeat(40)+'!')",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(200_000);
        let start = std::time::Instant::now();
        let error = engine.eval_script(source).expect_err(source);
        let elapsed = start.elapsed();
        assert_eq!(
            error.kind,
            crate::error::ErrorKind::InternalError,
            "{source}"
        );
        assert_eq!(error.message, LOOPS, "{source}");
        assert_eq!(engine.realm().vm.fuel, 0, "{source}");
        let limit = if cfg!(debug_assertions) {
            std::time::Duration::from_secs(10)
        } else {
            std::time::Duration::from_millis(100)
        };
        assert!(elapsed < limit, "{source}: {elapsed:?}");
    }
}

#[test]
fn normal_patterns_keep_results() {
    check("'abc123'.match(/\\d+/)[0]", "123");
    check("/a(b|c)+d/.test('abcbcd')", "true");
    check("'aaa'.replace(/(a)(a)/,'$2$1')", "aaa");
    check("/(?<x>a)|(?<x>b)\\k<x>/.test('bb')", "true");
    check("/(?:a|a)*$/.test('a'.repeat(20)+'!')", "true");
    check("/(a+)+b/.test('a'.repeat(20)+'!')", "false");
}

#[test]
fn own_regex_charges_fuel_instead_of_reporting_no_match() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var text = 'x'.repeat(100) + 'bb';")
        .expect("setup");
    engine.realm_mut().vm.reset_fuel(1);
    let error = engine
        .eval_script("/(?<x>a)|(?<x>b)\\k<x>/.test(text)")
        .expect_err("small fuel");
    assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(error.message, LOOPS);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(10_000);
    assert_eq!(
        engine
            .eval_script("/(?<x>a)|(?<x>b)\\k<x>/.test(text)")
            .expect("enough fuel"),
        "true"
    );
}

#[test]
fn regexp_calls_charge_fuel_consistently_and_reset() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var re = /a(b|c)+d/; var text = 'a' + 'bc'.repeat(100) + 'd';")
        .expect("setup");
    engine.realm_mut().vm.reset_fuel(10_000);
    assert_eq!(engine.eval_script("re.test(text)").expect("first"), "true");
    let first_used = 10_000 - engine.realm().vm.fuel;
    assert!(first_used > 0, "fuel {}", engine.realm().vm.fuel);
    engine.realm_mut().vm.reset_fuel(10_000);
    assert_eq!(engine.eval_script("re.test(text)").expect("second"), "true");
    assert_eq!(10_000 - engine.realm().vm.fuel, first_used);
    for (source, expected) in [
        ("text.match(/a(b|c)+d/)[0].length", "202"),
        ("text.replace(/a(b|c)+d/, 'x')", "x"),
        ("re.exec(text)[0].length", "202"),
    ] {
        engine.realm_mut().vm.reset_fuel(10_000);
        let result = engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(result, expected, "{source}");
        assert!(engine.realm().vm.fuel < 10_000, "{source}");
    }
    engine.realm_mut().vm.reset_fuel(1);
    let error = engine
        .eval_script("/(?:a|a)*$/.test('a'.repeat(22)+'!')")
        .expect_err("exhausted");
    assert_eq!(error.message, LOOPS);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(200_000);
    assert_eq!(
        engine
            .eval_script("'abc123'.match(/\\d+/)[0]")
            .expect("reset budget"),
        "123"
    );
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine
            .eval_script("'abc123'.match(/\\d+/)[0]")
            .expect("unbounded"),
        "123"
    );
}

#[test]
fn regexp_fuel_error_matches_loop_fuel_error() {
    for source in ["while (true) {}", "/(?:a|a)*$/.test('a'.repeat(22)+'!')"] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(200_000);
        let error = engine.eval_script(source).expect_err(source);
        assert_eq!(
            error.kind,
            crate::error::ErrorKind::InternalError,
            "{source}"
        );
        assert_eq!(error.message, LOOPS, "{source}");
        assert_eq!(engine.realm().vm.fuel, 0, "{source}");
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(200_000);
        let caught = engine
            .eval_script(&format!(
                "var caught = false; try {{ {source}; }} catch (e) {{ caught = true; }} caught"
            ))
            .expect_err("fuel error is uncatchable");
        assert_eq!(
            caught.kind,
            crate::error::ErrorKind::InternalError,
            "{source}"
        );
        assert_eq!(caught.message, LOOPS, "{source}");
        assert_eq!(engine.realm().vm.fuel, 0, "{source}");
    }
}

#[test]
fn production_fuel_skips_failed_leading_char_loop_run() {
    const PRODUCTION_LOOP_FUEL: u64 = 50_000_000;
    for (source, expected) in [
        (r#"/\s+$/.test(" ".repeat(20000)+"x")"#, "false"),
        (r#"/\s+$/.test(" ".repeat(100000)+"x")"#, "false"),
        (r#"/\s+$/.test(" ".repeat(100000))"#, "true"),
        (r#"("a  b"+" ".repeat(50000)).replace(/\s+$/,"")"#, "a  b"),
        (
            r#"var m=/x*y/.exec("x".repeat(100000)+"zxxy"); m.index+":"+m[0].length"#,
            "100001:3",
        ),
        (r#"/x*y/.test("x".repeat(1000000))"#, "false"),
        (r#"/a+b/.exec("aaacaab").index"#, "4"),
        (r#"/a{2,}b/.exec("aaacabaab").index"#, "6"),
        (r#"/a+?b/.exec("aacab").index"#, "3"),
        (r#"/a+(?<=^aa)b/.exec("aab").index"#, "0"),
        (r#"/(a+)b\1/.exec("aabab").index"#, "1"),
        (r#"/a+|b/.exec("cb").index"#, "1"),
        (
            r#"var r=/\s+$/y; r.lastIndex=1; var m=r.exec("a  "); [m.index,m[0].length,r.lastIndex].join(":")"#,
            "1:2:3",
        ),
        (r#""aab aac".replace(/a+b/g,"-")"#, "- aac"),
        (r#"/a{2,}b/.test("a".repeat(100000))"#, "false"),
        (r#"/a+?b/.test("a".repeat(100000))"#, "false"),
        (r#"/😀+$/u.test("😀".repeat(50000)+"x")"#, "false"),
        (r#"/😀+$/u.test("😀".repeat(50000))"#, "true"),
        (r#"/😀+$/v.test("😀".repeat(50000)+"x")"#, "false"),
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(PRODUCTION_LOOP_FUEL);
        let result = engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(result, expected, "{source}");
    }
}

#[test]
fn a_class_with_the_v_flag_reserves_only_a_repeated_punctuator() {
    for (source, expected) in [
        (
            r#""a$(*+.?[]^{|}b".replace(/[$\(\)*+.?\[\\\]^\{\|\}]/gv,"-")"#,
            "a------------b",
        ),
        (r#""*+&".replace(/[*+]/gv,"-")"#, "--&"),
        (r#""ab&".replace(/[\w&&b]/gv,"-")"#, "a-&"),
        (r#""ab&c".replace(/[a&b]/gv,"-")"#, "---c"),
        (r#""a&'.b".replace(/[a&-.]/gv,"-")"#, "----b"),
        (
            r#"["**","++","&&","a!!","..b","^^^","a&&&"].filter(s=>{try{new RegExp("["+s+"]","v");return true}catch(e){return e.name!=="SyntaxError"}}).length"#,
            "0",
        ),
        (r#"/[**]/u.test("*")"#, "true"),
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        let result = engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(result, expected, "{source}");
    }
}

#[test]
fn production_fuel_finishes_d8_bounded_patterns() {
    // Same value as DEFAULT_LOOP_FUEL in packages/core/src/js/wind_v8_host/handles.rs.
    const PRODUCTION_LOOP_FUEL: u64 = 50_000_000;
    for (source, expected) in [
        ("/(?:a|a)*$/.test('a'.repeat(22)+'!')", "true"),
        ("/(a+)+b/.test('a'.repeat(24)+'!')", "false"),
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(PRODUCTION_LOOP_FUEL);
        let start = std::time::Instant::now();
        let result = engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        let elapsed = start.elapsed();
        assert_eq!(result, expected, "{source}");
        let limit = if cfg!(debug_assertions) {
            std::time::Duration::from_secs(240)
        } else {
            std::time::Duration::from_secs(1)
        };
        assert!(elapsed < limit, "{source}: {elapsed:?}");
    }
}

#[test]
fn backtracking_restores_nested_loops_and_open_groups() {
    let source = r#"
        [/(?:(?:-+)+){2,}b?a*/.exec('aab--'), /((a?)+)*c/.test('aaaa'),
         /(?:(?:a?|b)?){2}c/.test('aab'), /(a?\1)a/.exec('a'), /(a*\1)a/.exec('aa'),
         /(a{0,2}\1)(?=a){2}/.exec('-ab-a'), /([ab]{2}|\1\b){2}/.exec('aac'),
         /((a)|b)*c/.exec('abc')].map((m) => JSON.stringify(m)).join(' ')
    "#;
    assert_eq!(
        crate::eval_fresh(source).unwrap(),
        r#"["--"] false false ["a",""] ["aa","a"] ["",""] ["aa","aa"] ["abc","b",null]"#
    );
}

#[test]
fn case_rules_differ_between_unicode_and_other_patterns() {
    // Outside unicode mode a character beyond ASCII never equals an ASCII one.
    check(
        r#"[/\u212a/i.test("k"), /\u212a/iu.test("k"), /[a-z]/i.test("\u017f"),
            /[a-z]/iu.test("\u017f"), /\W/i.test("\u017f"), /\W/iu.test("\u017f")].join()"#,
        "false,true,false,true,true,false",
    );
    check(
        r#"["\u03c2", "\u03c3", "\u03a3"].map((c) => /[\u03c2]/i.test(c) && /\u03c3/i.test(c)).join()"#,
        "true,true,true",
    );
}

#[test]
fn a_group_reference_does_not_match_half_of_a_pair() {
    check(
        r#"[/(\ud83d)\1/u.test("\ud83d\ud83d\ude00"), /(\ud83d)\1/.test("\ud83d\ud83d\ude00"),
            /(\u{1f600})\1/u.test("\u{1f600}\u{1f600}")].join()"#,
        "false,true,true",
    );
}

#[test]
#[rustfmt::skip]
fn flag_getters_require_a_regexp_receiver() {
    check(
        "var g=Object.getOwnPropertyDescriptor(RegExp.prototype,'global').get;\
         var out=[];for(var v of [Object.create(RegExp.prototype),{},Object.prototype]){\
         try{g.call(v);out.push('ok')}catch(e){out.push(e.name)}}\
         out.push(RegExp.prototype.global===undefined,/a/g.global,/a/.global);out.join('|')",
        "TypeError|TypeError|TypeError|true|true|false",
    );
}

#[test]
#[rustfmt::skip]
fn species_default_keeps_the_intrinsic_regexp_constructor() {
    check(
        "var Intrinsic=RegExp;RegExp.prototype.constructor=undefined;\
         globalThis.RegExp=function(){throw new Error('patched')};\
         var pieces='ab'.split(/a/);\
         var ok=pieces.length===2&&pieces[0]===''&&pieces[1]==='b';\
         RegExp=Intrinsic;ok",
        "true",
    );
}

#[test]
fn generic_protocol_loops_charge_fuel() {
    for source in [
        "var r={flags:'g',exec:function(){return ['','']}};\
         RegExp.prototype[Symbol.match].call(r,'')",
        "var r=/a/;r.exec=function(){return {length:9e15,0:'',index:0}};\
         'a'.replace(r,'')",
        "var fake={lastIndex:0,exec:function(){this.lastIndex=1;\
         return {length:9e15,0:''}}};\
         var o={flags:'',constructor:{[Symbol.species]:function(){return fake}}};\
         RegExp.prototype[Symbol.split].call(o,'a',1e9)",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine.eval_script(source).expect_err(source);
        assert_eq!(
            error.kind,
            crate::error::ErrorKind::InternalError,
            "{source}"
        );
        assert_eq!(error.message, LOOPS, "{source}");
        assert_eq!(engine.realm().vm.fuel, 0, "{source}");
    }
}

#[test]
fn replacement_digits_and_named_groups_keep_code_units() {
    check(r#"'x'.replace(/(x)/, '$\u0131')"#, "$ı");
    check(r#"'x'.replace(/(x)/, '$\u01301')"#, "$İ1");
    check(r#"'x'.replace(/(x)/, '$1')"#, "x");
    check(
        r#"'abcdefghij'.replace(/(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)/, '$10')"#,
        "j",
    );
    check(
        r#"var s = '\uD800'; var r = /(?<a>x)/;
           r.exec = function() { return { length: 2, 0: 'x', 1: 'x', index: 0, input: 'x',
               groups: Object.defineProperty({}, s, { value: 'hit' }) }; };
           'x'.replace(r, '$<' + s + '>')"#,
        "hit",
    );
    check(r#"'x'.replace(/(?<a>x)/, '$<\uD800>')"#, "");
    check(r#"'x'.replace(/(?<a>x)/, '$<a>')"#, "x");
}

#[test]
fn regexp_to_string_keeps_lone_surrogates() {
    check(
        r#"var s = new RegExp('\uD800');
           [s.source.charCodeAt(0), s.toString().length, s.toString().charCodeAt(1)].join('|')"#,
        "55296|3|55296",
    );
    check("new RegExp('a').toString()", "/a/");
}

#[test]
fn pattern_id_cache_isolates_heaps_and_invalidates_after_gc() {
    let mut first = crate::Engine::new().expect("engine");
    let mut second = crate::Engine::new().expect("engine");
    assert_eq!(
        first.eval_script("/^abc$/.test('abc')").expect("first"),
        "true"
    );
    assert_eq!(
        second.eval_script("/^xyz$/.test('abc')").expect("second"),
        "false"
    );

    let snapshot = crate::realm::RealmSnapshot::build().expect("snapshot");
    let mut snap_a = crate::Engine::from_snapshot(&snapshot);
    let mut snap_b = crate::Engine::from_snapshot(&snapshot);
    assert_eq!(
        snap_a.realm().vm.heap.gc_count(),
        snap_b.realm().vm.heap.gc_count()
    );
    assert_ne!(snap_a.realm().vm.heap.id(), snap_b.realm().vm.heap.id());
    let source_a = snap_a.realm_mut().vm.heap.alloc_latin1(b"abc");
    let source_b = snap_b.realm_mut().vm.heap.alloc_latin1(b"xyz");
    assert_eq!(source_a, source_b);
    let flags = crate::parser::RegExpFlags(0);
    let compiled_a =
        super::engine::compile(&mut snap_a.realm_mut().vm, source_a, flags).expect("compile abc");
    let compiled_b =
        super::engine::compile(&mut snap_b.realm_mut().vm, source_b, flags).expect("compile xyz");
    let vm_a = &mut snap_a.realm_mut().vm;
    let abc_a = vm_a.heap.alloc_latin1(b"abc");
    let xyz_a = vm_a.heap.alloc_latin1(b"xyz");
    assert!(
        compiled_a
            .exec_heap_fuel(vm_a, abc_a, 0)
            .expect("match")
            .is_some()
    );
    assert!(
        compiled_a
            .exec_heap_fuel(vm_a, xyz_a, 0)
            .expect("miss")
            .is_none()
    );
    let vm_b = &mut snap_b.realm_mut().vm;
    let abc_b = vm_b.heap.alloc_latin1(b"abc");
    let xyz_b = vm_b.heap.alloc_latin1(b"xyz");
    assert!(
        compiled_b
            .exec_heap_fuel(vm_b, xyz_b, 0)
            .expect("match")
            .is_some()
    );
    assert!(
        compiled_b
            .exec_heap_fuel(vm_b, abc_b, 0)
            .expect("miss")
            .is_none()
    );

    let mut vm = crate::vm::Vm::new();
    let source = vm.heap.alloc_latin1(b"ab");
    let compiled = super::engine::compile(&mut vm, source, flags).expect("compile ab");
    drop(compiled);
    let before = vm.heap.gc_count();
    vm.collect_young(&mut crate::DefaultHost);
    assert!(vm.heap.gc_count() > before);
    assert!(vm.heap.strings.get(source).is_none());
    let reused = vm.heap.alloc_latin1(b"cd");
    assert_eq!(reused, source);
    let compiled = super::engine::compile(&mut vm, reused, flags).expect("compile cd");
    let ab = vm.heap.alloc_latin1(b"ab");
    let cd = vm.heap.alloc_latin1(b"cd");
    assert!(
        compiled
            .exec_heap_fuel(&mut vm, ab, 0)
            .expect("miss")
            .is_none()
    );
    assert!(
        compiled
            .exec_heap_fuel(&mut vm, cd, 0)
            .expect("match")
            .is_some()
    );

    let mut engine = crate::Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script("new RegExp('a' + 'b').test('ab')")
            .expect("latin1"),
        "true"
    );
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("new RegExp('c' + 'd').test('ab')")
            .expect("miss"),
        "false"
    );
    assert_eq!(
        engine
            .eval_script("new RegExp('c' + 'd').test('cd')")
            .expect("hit"),
        "true"
    );
    assert_eq!(
        engine
            .eval_script(r"new RegExp('\u2603').test('\u2603')")
            .expect("utf16"),
        "true"
    );
}

#[test]
fn inline_regexp_gc_compile_write_barrier_and_ctor_handle() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(r#"var r = /abc/gi; r.extra = 42; var c = new RegExp("x" + "y", "m");"#)
        .expect("setup");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(
                r#"r.source + ":" + r.flags + ":" + r.extra + ":" + r.test("ABC") +
                   ":" + c.source + ":" + c.flags + ":" + c.test("xy")"#,
            )
            .expect("promoted"),
        "abc:gi:42:true:xy:m:true"
    );
    engine
        .eval_script(r#"r.compile("n" + "e" + "w" + String(7), "s");"#)
        .expect("compile");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    engine
        .eval_script(r#"var fill = []; for (var i = 0; i < 200; i++) fill.push("y" + i);"#)
        .expect("fill");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(
                r#"r.source + ":" + r.flags + ":" + r.test("new7") + ":" + r.test("abc")"#,
            )
            .expect("recompiled"),
        "new7:s:true:false"
    );
    engine
        .eval_script(r#"var f = Object.freeze(Object.assign(/z/, { k: 1 }));"#)
        .expect("freeze");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(r#"f.source + ":" + f.k + ":" + f.test("z")"#)
            .expect("frozen"),
        "z:1:true"
    );
}

#[test]
fn regexp_to_string_checks_budget_and_getter_order() {
    check(
        "var log=[];RegExp.prototype.toString.call({get source(){log.push('source');return 'a'},get flags(){log.push('flags');return 'g'}})+'|'+log.join()",
        "/a/g|source,flags",
    );
    let mut r = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let mut leaf = r.vm.heap.strings.intern_latin1(b"a");
    for _ in 0..28 {
        leaf = r.vm.heap.strings.try_rope(leaf, leaf).expect("rope grows");
    }
    let huge = V::from_string(leaf);
    r.vm.root_temp(huge);
    let target = eval(&mut r, "var o={};o");
    let source_atom = r.vm.atoms.intern("source");
    let flags_atom = r.vm.atoms.intern("flags");
    crate::vm::set_property(&mut r.vm, &mut host, target, source_atom, huge, false)
        .expect("source");
    crate::vm::set_property(&mut r.vm, &mut host, target, flags_atom, huge, false).expect("flags");
    let error = super::regexp_to_string(&mut r.vm, &mut host, target, &[]).expect_err("too large");
    assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
}

#[test]
fn replacer_primitive_checks_string_budget() {
    check(r#""ab".replace(/b/, function(){ return 7 })"#, "a7");
    let mut r = Realm::new().expect("realm");
    let mut host = DefaultHost;
    r.vm.heap.strings.set_max_string_units(1 << 20);
    let mut leaf = r.vm.heap.strings.intern_latin1(b"a");
    for _ in 0..20 {
        leaf = r.vm.heap.strings.try_rope(leaf, leaf).expect("rope grows");
    }
    let huge = V::from_string(leaf);
    r.vm.root_temp(huge);
    let globals = r.vm.global_object.expect("global");
    let atom = r.vm.atoms.intern("huge");
    crate::vm::set_property(
        &mut r.vm,
        &mut host,
        V::from_object(globals),
        atom,
        huge,
        false,
    )
    .expect("set huge");
    let input = eval(&mut r, "var s='ab';s");
    let rx = eval(&mut r, "var re=/b/;re");
    let replacer = eval(&mut r, "var fn=function(){return huge};fn");
    let error =
        regexp_replace(&mut r.vm, &mut host, rx, &[input, replacer]).expect_err("too large");
    assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
}

#[test]
fn compiling_large_patterns_spends_fuel_and_cached_ones_do_not() {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let flags = crate::parser::RegExpFlags(0);
    let source = vm.heap.strings.intern_str(&"a".repeat(20_000));
    vm.reset_fuel(10_000);
    let before = vm.fuel;
    super::engine::compile(vm, source, flags).expect("compile");
    let spent = before - vm.fuel;
    assert!(spent >= 625, "compile spent {spent} steps");
    vm.reset_fuel(10_000);
    super::engine::compile(vm, source, flags).expect("cached");
    assert_eq!(vm.fuel, 10_000, "cached compile is free");
    let other = vm.heap.strings.intern_str(&"b".repeat(20_000));
    vm.reset_fuel(500);
    let error = super::engine::compile(vm, other, flags).expect_err("compile fuel");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}

fn install_gc(engine: &mut crate::Engine) {
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("gc");
    let value = vm.register_native(atom, crate::builtins::error::gc_native);
    vm.declare_global(atom, value, true);
}

#[test]
fn replace_result_getters_cannot_reuse_the_matched_string() {
    let mut engine = crate::Engine::new().expect("engine");
    install_gc(&mut engine);
    let source = concat!(
        "var junk=[];var r=/x/;",
        "r.exec=function(){var result={length:1,0:['mat','ched'].join('')};",
        "Object.defineProperty(result,'index',{get:function(){",
        "result[0]='other';gc();",
        "for(var i=0;i<256;i++)junk.push('c'+i);return 0;}});return result;};",
        "r[Symbol.replace]('abc','[$&]')"
    );
    assert_eq!(engine.eval_script(source).expect("replace"), "[matched]");
}

#[test]
fn constructor_keeps_source_across_new_target_prototype_gc() {
    let mut engine = crate::Engine::new().expect("engine");
    install_gc(&mut engine);
    let source = concat!(
        "var junk=[],s=['a','b','c'].join(''),re=new RegExp(s);s=null;",
        "var nt=function(){}.bind(null);",
        "Object.defineProperty(nt,'prototype',{get:function(){",
        "re.compile('z');gc();",
        "for(var i=0;i<256;i++)junk.push('c'+i);return RegExp.prototype;}});",
        "Reflect.construct(RegExp,[re],nt).source"
    );
    assert_eq!(engine.eval_script(source).expect("construct"), "abc");
}

#[test]
fn compile_keeps_source_across_flags_conversion_gc() {
    let mut engine = crate::Engine::new().expect("engine");
    install_gc(&mut engine);
    let source = concat!(
        "var junk=[],r=/a/;",
        "var pat={toString:function(){return ['a','b'].join('');}};",
        "var flags={toString:function(){gc();",
        "for(var i=0;i<256;i++)junk.push('c'+i);return '';}};",
        "r.compile(pat,flags);r.source"
    );
    assert_eq!(engine.eval_script(source).expect("compile"), "ab");
}

#[test]
fn split_shortcut_window_anchor_and_regress_scratch() {
    check(
        r#"(() => {
            const out = [];
            const r = /\s?;\s?/;
            const a = "a ; b".split(r);
            out.push(a.join("|") + ":" + RegExp.lastMatch);
            const b = "abc".split(r);
            out.push(b.join("|") + ":" + RegExp.lastMatch);
            const c = "a;b;c".split(r);
            out.push(c.join("|") + ":" + RegExp.lastMatch);
            const d = "a b".split(r);
            out.push(d.join("|") + ":" + RegExp.lastMatch);
            const e = ";a;".split(r);
            out.push(e.join("|") + ":" + RegExp.lastMatch);
            const long = ("a".repeat(100) + ";" + "b".repeat(100)).split(r);
            out.push(long.length + ":" + long[0].length + ":" + long[1].length
                + ":" + RegExp.lastMatch);
            return out.join("~");
        })()"#,
        "a|b: ; ~abc: ; ~a|b|c:;~a b:;~|a|:;~2:100:100:;",
    );
    check(
        r#"[
            "a,b c+d".split(/[+, ]/).join("|"),
            "abc".split(/[+, ]/).join("|"),
            "a  b\tc".split(/\s+/).join("|"),
            "abc".split(/\s+/).join("|")
        ].join("~")"#,
        "a|b|c|d~abc~a|b|c~abc",
    );
    check(
        r#"(() => {
            const out = [];
            out.push("a ; b;c".split(/(\s?;\s?)/).join("|"));
            out.push("ab".split(/(?:)/).join("|"));
            /(x)/.exec("x");
            out.push("abc".split(/$/).join("|") + ":" + RegExp.lastMatch);
            out.push("".split(/a/).join("|"));
            return out.join("~");
        })()"#,
        "a| ; |b|;|c~a|b~abc:x~",
    );
    check(
        r#"[
            "a,b,c".split(/,/, -1).join("|"),
            "a,b,c".split(/,/, 0).length,
            "a,b,c".split(/,/, 2).join("|"),
            "a,b,c".split(/,/, undefined).join("|")
        ].join("~")"#,
        "a|b|c~0~a|b~a|b|c",
    );
    check(
        r#"(() => {
            const log = [];
            const orig = Object.getOwnPropertyDescriptor(RegExp, Symbol.species);
            Object.defineProperty(RegExp, Symbol.species, {
                configurable: true,
                get: function() { log.push("species"); return RegExp; }
            });
            const a = "a,b".split(/,/).join("|");
            Object.defineProperty(RegExp, Symbol.species, orig);
            const origSplit = RegExp.prototype[Symbol.split];
            RegExp.prototype[Symbol.split] = function() {
                log.push("split");
                return ["custom"];
            };
            const b = "a,b".split(/,/).join("|");
            RegExp.prototype[Symbol.split] = origSplit;
            const c = "a,b".split(/,/y).join("|");
            return [a, b, c, log.join(",")].join("~");
        })()"#,
        "a|b~custom~a|b~species,split",
    );
    let template = r#"(() => {
        const w = "\u2030".repeat(LEN);
        const a = w + "a;b";
        const b = w + 'x"\\/Qngr(-42)\\/"z';
        const m = b.match(/(^|[^\\])"\\\/Qngr\((-?[0-9]+)\)\\\/"/g);
        const c = w + "ab-cd";
        const mc = c.match(/ab|cd/g);
        return [a.split(/\s?;\s?/).join("|"), m.length, m[0], mc.join(",")].join("~");
    })()"#;
    for len in 0..=25usize {
        let source = template.replace("LEN", &format!("{len}"));
        let wide = "\u{2030}".repeat(len);
        let expected = format!("{}a|b~1~x\"\\/Qngr(-42)\\/\"~ab,cd", wide);
        assert_eq!(crate::eval_fresh(&source).expect(&source), expected);
    }
    check(
        r#"[String("aaab".match(/(a+?)+?b/)), String("ababa".match(/(?:a|ab)+?a/)),
            "aaaa".match(/(a+)\1/).join(","),
            [ "aba".match(/(?:(a)|b)+\1/)[0],
              String("aba".match(/(?:(a)|b)+\1/)[1]) ].join(",")].join("~")"#,
        "aaab,a~aba~aaaa,aa~ab,undefined",
    );
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            r#"var cat = /(?:a|a)*$/y; cat.exec("a");
               var cap = /(a)(b)/; var plain = /\w+/;
               var long = "a".repeat(80) + "!";"#,
        )
        .expect("warmup");
    engine.realm_mut().vm.reset_fuel(2_000);
    let error = engine
        .eval_script("cat.lastIndex = 1; cat.exec(long)")
        .expect_err("exhaust");
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    assert_eq!(
        engine
            .eval_script(
                r#"var m = cap.exec("xaby"); [m[1], m[2], RegExp.$1, RegExp.$2].join(",")"#
            )
            .expect("capture recovery"),
        "a,b,a,b"
    );
    assert_eq!(
        engine
            .eval_script(r#"plain.exec("!!hi!!")[0]"#)
            .expect("plain recovery"),
        "hi"
    );
}
