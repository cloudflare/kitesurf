// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

use super::{check, eval, plain};
use crate::realm::Realm;

/// Runs a script as is, and again with an `exec` that only forwards. The second run sends every
/// operation down the generic path, which has to report the same results and side effects.
fn same_on_both_paths(body: &str) {
    const FORWARD: &str = "(function(){var e=RegExp.prototype.exec;\
        RegExp.prototype.exec=function(s){return e.call(this,s)}})();";
    let direct = crate::eval_fresh(body).expect("direct");
    let forwarded = crate::eval_fresh(&format!("{FORWARD}{body}")).expect("forwarded");
    let mut lines = direct.split('\n').zip(forwarded.split('\n'));
    if let Some((direct, forwarded)) = lines.find(|(direct, forwarded)| direct != forwarded) {
        assert_eq!(direct, forwarded);
    }
    assert_eq!(direct.len(), forwarded.len());
    assert!(direct.lines().count() > 10, "{direct}");
}

const REPORT: &str = r#"
    var out = [];
    function show(v) {
        if (v === undefined) return 'undefined';
        if (Array.isArray(v)) {
            var own = Object.getOwnPropertyNames(v).filter(function(k) { return !/^\d+$|^length$/.test(k); });
            return '[' + v.map(show).join(',') + own.map(function(k) { return ';' + k + '=' + show(v[k]); }).join('') + ']';
        }
        if (v !== null && typeof v === 'object') {
            return '{' + Object.keys(v).map(function(k) { return k + ':' + show(v[k]); }).join(',') + '}';
        }
        return typeof v + ' ' + String(v);
    }
    function statics() {
        return ['input', 'lastMatch', 'lastParen', 'leftContext', 'rightContext', '$1', '$2', '$9']
            .map(function(k) { return RegExp[k]; }).join('~');
    }
    function run(source, flags, subject, start, operation) {
        var r = typeof source === 'function' ? source() : new RegExp(source, flags);
        var result, recorded;
        if (start !== 0) r.lastIndex = start;
        // A failed match keeps the old statics. They would hold the line reported last, which
        // holds the one before it, so the report would double in size with every line.
        /(s)e(e)d/.exec('seed');
        try { result = OPERATIONS[operation](r, subject); } catch (e) { result = e.name; }
        recorded = statics();
        out.push([source, flags, subject.length, start, operation, show(result), r.lastIndex,
            Object.getOwnPropertyNames(r).join(), recorded].join(' | ').replace(/\n/g, '\\n'));
    }
    function replacer() {
        var recorded = statics();
        return '<' + Array.prototype.map.call(arguments, show).join(',') + recorded + '>';
    }
    var OPERATIONS = {
        exec: function(r, s) { return r.exec(s); },
        test: function(r, s) { return r.test(s); },
        match: function(r, s) { return s.match(r); },
        matchAll: function(r, s) { return Array.from(RegExp.prototype[Symbol.matchAll].call(r, s)); },
        search: function(r, s) { return s.search(r); },
        split: function(r, s) { return s.split(r); },
        splitLimit: function(r, s) { return s.split(r, 2); },
        replaceFn: function(r, s) { return s.replace(r, replacer); },
        replaceWide: function(r, s) { return s.replace(r, '\u03c0$&'); },
        replacePlain: function(r, s) { return s.replace(r, '-$$-'); },
        replaceRefs: function(r, s) { return s.replace(r, "$1[$2|$01|$10|$0|$&]$`$'$"); },
        replaceNamed: function(r, s) { return s.replace(r, '$<x>$<y>$<$1'); }
    };
    function each(lists) {
        var total = lists.reduce(function(n, list) { return n * list.length; }, 1);
        for (var at = 0; at < total; at += STRIDE) {
            var rest = at;
            run.apply(null, lists.map(function(list) {
                var picked = list[rest % list.length];
                rest = Math.floor(rest / list.length);
                return picked;
            }));
        }
        return out.join('\n');
    }
    var SUBJECTS = ['', 'a', 'ab', 'aab b', 'ba1 a2\nab', 'caf\u00e9 \u00e9a', '\ud83d\ude00a\ud83d',
        'x, y ,z', new Array(60).join('ab ') + 'a1'];
"#;

/// A collection runs before every allocation in the other build, so it takes far fewer of the
/// combinations. The strides share no factor with any list, so each list is still covered.
fn stride(step: usize) -> usize {
    if cfg!(feature = "gc_zeal") {
        step * 17
    } else {
        step
    }
}

#[test]
fn constructed_regexps_agree_with_the_generic_path() {
    let step = stride(29);
    same_on_both_paths(&format!(
        r#"var STRIDE = {step};{REPORT}
        var SOURCES = ['a', '(a)|b', '(?<x>a)(?<y>b)?', '(a*)*b?', '^a', 'b$', '\\b', '', '[^a]', '(?=a)', '.',
            '\\s*,\\s*', '(\\w)(\\d)?', '\\u00e9', '[\\u00e0-\\u00fd]+', '\\ud83d', '(?<=a)b', 'a|', '(z)?a', '\\d$'];
        var FLAGS = ['', 'g', 'y', 'gy', 'gi', 'u', 'gu', 'gm', 'dg', 'v'];
        each([SOURCES, FLAGS, SUBJECTS, [0, 1, 4], Object.keys(OPERATIONS)])"#
    ));
}

#[test]
fn literals_agree_with_the_generic_path() {
    let step = stride(1);
    same_on_both_paths(&format!(
        r#"var STRIDE = {step};{REPORT}
        var LITERALS = [function() {{ return /a/; }}, function() {{ return /(a)(b)?/g; }}, function() {{ return /b/y; }},
            function() {{ return /(?:)/gu; }}, function() {{ return Object.freeze(/a/g); }},
            function() {{ return Object.freeze(/a/); }}, function() {{ var r = /a/g; r.extra = 1; return r; }}];
        each([LITERALS, [''], SUBJECTS, [0], Object.keys(OPERATIONS)])"#
    ));
}

#[test]
fn replaced_protocol_members_are_honored() {
    check(
        "var a=[];a.push('aa'.replace(/a/g,'b'));var e=RegExp.prototype.exec;\
         RegExp.prototype.exec=function(){return null};a.push('aa'.replace(/a/g,'b'),/a/.test('a'));\
         RegExp.prototype.exec=e;a.push('aa'.replace(/a/g,'b'),/a/.test('a'));a.join()",
        "bb,aa,false,bb,true",
    );
    check(
        "var a=['aa'.replace(/a/g,'b')];\
         Object.defineProperty(RegExp.prototype,'global',{get:function(){return false}});\
         a.push('aa'.replace(/a/g,'b'));a.join()",
        "bb,ba",
    );
    check(
        "var a=['aa'.replace(/a/g,'b')];\
         Object.defineProperty(RegExp.prototype,'flags',{get:function(){return ''}});\
         a.push('aa'.replace(/a/g,'b'));a.join()",
        "bb,ba",
    );
    check(
        "var r=/a/g;r.exec=function(){return null};var s=/a/g;\
         Object.defineProperty(s,'flags',{value:''});['aa'.replace(r,'b'),'aa'.replace(s,'b')].join()",
        "aa,ba",
    );
    check(
        "var seen=0;RegExp.prototype.lastIndex={valueOf:function(){seen++;return 0}};\
         /a/.exec('a');delete RegExp.prototype.lastIndex;/a/.exec('a');seen",
        "0",
    );
    check(
        "class R extends RegExp{exec(s){return null}};class S extends RegExp{};\
         ['aa'.replace(new R('a','g'),'b'),'aa'.replace(new S('a','g'),'b')].join()",
        "aa,bb",
    );
}

#[test]
fn removed_and_redefined_members_are_honored() {
    for change in [
        "delete RegExp.prototype.flags",
        "Reflect.defineProperty(RegExp.prototype,'flags',{value:''})",
        "RegExp.prototype.__defineGetter__('flags',function(){return ''})",
        "Object.defineProperties(RegExp.prototype,{flags:{value:'i'}})",
    ] {
        check(
            &format!(
                "var a=['aa'.replace(/a/g,'b')];{change};a.push('aa'.replace(/a/g,'b'));a.join()"
            ),
            "bb,ba",
        );
    }
    check(
        "var r=/a/g,s=/a/g;Object.setPrototypeOf(r,{exec:function(){return null}});\
         [RegExp.prototype[Symbol.replace].call(r,'aa','b'),'aa'.replace(s,'b')].join()",
        "aa,bb",
    );
}

/// The other tests would also pass if every RegExp took the generic path, which is how the short
/// one could be lost without anybody noticing.
#[test]
fn ordinary_regexps_take_the_short_path() {
    let mut realm = Realm::new().expect("realm");
    for (source, expected) in [
        ("/a/g", true),
        ("new RegExp('a','y')", true),
        (
            "(function(){var r=/a/g;r.exec('a');r.lastIndex=7;return r})()",
            true,
        ),
        ("(function(){var r=/a/g;r.lastIndex='1';return r})()", false),
        ("(function(){var r=/a/g;r.exec=r.exec;return r})()", false),
        ("Object.freeze(/a/g)", false),
        ("new (class extends RegExp{})('a')", false),
        (
            "(function(){var r=/a/g;Object.defineProperty(r,'lastIndex',{value:1});return r})()",
            true,
        ),
        ("RegExp.prototype.exec=function(){};/a/g", false),
    ] {
        let value = eval(&mut realm, source);
        assert_eq!(plain::is_plain(&mut realm.vm, value), expected, "{source}");
    }
}

/// A string calls these methods itself while they are built in, so it has to notice when a page
/// has put something else in their place.
#[test]
fn replaced_methods_for_strings_are_honored() {
    for (source, expected) in [
        (
            "var a=['aa'.replace(/a/g,'b')],o=RegExp.prototype[Symbol.replace];\
             RegExp.prototype[Symbol.replace]=function(s,r){return 'own '+s+r};\
             a.push('aa'.replace(/a/g,'b'),/a/.test('a'));RegExp.prototype[Symbol.replace]=o;\
             a.push('aa'.replace(/a/,'b'));a.join()",
            "bb,own aab,true,ba",
        ),
        (
            "var seen=0,o=RegExp.prototype[Symbol.replace];\
             Object.defineProperty(RegExp.prototype,Symbol.replace,{get:function(){seen++;\
             return o}});\
             ['aa'.replace(/a/g,'b'),'aa'.replaceAll(/a/g,'c'),seen].join()",
            "bb,cc,2",
        ),
        (
            "var seen=0,o=RegExp.prototype[Symbol.match];\
             Object.defineProperty(RegExp.prototype,Symbol.match,{get:function(){seen++;\
             return o}});\
             ['aa'.replaceAll(/a/g,'b'),seen].join()",
            "bb,1",
        ),
        (
            "var r=/a/g;r[Symbol.replace]=function(){return 'mine'};\
             ['aa'.replace(r,'b'),'aa'.replaceAll(r,'b')].join()",
            "mine,mine",
        ),
        (
            "var m;try{'aa'.replaceAll(/a/,'b')}catch(e){m=e.name}\
             [m,'aa'.replaceAll(/a/g,'b'),'aab'.replaceAll(/a/gy,'b'),'ba'.replaceAll(/a/gy,\
             'c')].join()",
            "TypeError,bb,bbb,ba",
        ),
        (
            "delete RegExp.prototype[Symbol.replace];'/a/g'.replace(/a/g,'b')",
            "b",
        ),
    ] {
        check(source, expected);
    }
}

#[test]
fn replacers_get_every_match_and_may_do_anything() {
    for (source, expected) in [
        (
            "var r=/(\\w)(\\d)?/g,log=[];'a1b'.replace(r,function(){\
             log.push([].slice.call(arguments).map(String).join(':'));r.compile('z');\
             r.lastIndex=9});log.join()",
            "a1:a:1:0:a1b,b:b:undefined:2:a1b",
        ),
        (
            "'abcdefg'.replace(/./g,function(m,i){return [1,1.5,null,undefined,true,\
             {toString:function(){return 'o'}},'\\u03c0'][i]})",
            "11.5nullundefinedtrueo\u{3c0}",
        ),
        (
            "var n=0,e;try{'aaa'.replace(/a/g,function(){if(++n==2)throw 'stop';\
             return ''})}catch(x){e=x}\
             [n,e,'aaa'.replace(/a/g,function(){return n++})].join()",
            "2,stop,234",
        ),
        (
            "'a-b'.replace(/\\w/g,function(m){return '<'+'xyz'.replace(/y/,function(){\
             return m+m})+'>'})",
            "<xaaz>-<xbbz>",
        ),
        (
            "'k=v'.replace(/(?<l>\\w)=(?<r>\\w)/,function(){var g=arguments[arguments.length-1];\
             return arguments.length+g.r+g.l+Object.getPrototypeOf(g)})",
            "6vknull",
        ),
        (
            "[String,Math.max,function(m){return this===globalThis?m+m:''},\
             function(){'use strict';return String(this)},function(m){return m},async function(){},\
             function(a){return a+this.t}.bind({t:1})].map(function(f){return 'x'.replace(/x/,\
             f)}).join()",
            "x,NaN,xx,undefined,x,[object Promise],x1",
        ),
    ] {
        check(source, expected);
    }
}

#[test]
fn string_objects_are_replaced_in_like_their_text() {
    check(
        "[new String('a-b-c').replace(/-/g,'+'),'aa'.replace(/a/g,new String('b')),\
         Object('x-y').replaceAll(/-/g,function(m,i,s){return typeof s+i}),\
         'x'.replace(new String('x'),'y')].join()",
        "a+b+c,bb,xstring1y,y",
    );
}

/// The property is a slot of the object now, so every way to write it has to tell the collector
/// about an old RegExp that gets a young value.
#[test]
fn a_young_value_in_last_index_survives_a_young_collection() {
    for write in [
        "r.lastIndex=young()",
        "r['last'+'Index']=young()",
        "Reflect.set(r,'lastIndex',young())",
        "Object.defineProperty(r,'lastIndex',{value:young()})",
    ] {
        let mut realm = Realm::new().expect("realm");
        eval(
            &mut realm,
            "var r=/a/g;function young(){return {valueOf:function(){return 1}}}",
        );
        realm.vm.collect_garbage(&mut crate::DefaultHost);
        eval(&mut realm, write);
        realm.vm.collect_young(&mut crate::DefaultHost);
        eval(
            &mut realm,
            "var filler=[];for(var i=0;i<50;i++)filler.push({i:i})",
        );
        let found = eval(&mut realm, "r.exec('aaa').index*10+r.lastIndex");
        assert_eq!(found.as_i32(), Some(12), "{write}");
    }
}

#[test]
fn long_and_wide_replacements_are_put_together_correctly() {
    check(
        "var latin='\\u00e9,'.repeat(100),ascii='ab,'.repeat(100),wide='\\u03c0,'.repeat(100);\
         [latin.replace(/,/g,'')==='\\u00e9'.repeat(100),ascii.replace(/,/g,'')==='ab'.repeat(100),\
         ascii.replace(/b,/g,'\\u03c0')==='a\\u03c0'.repeat(100),wide.replace(/\\u03c0/g,'')===',\
         '.repeat(100),\
         ascii.replace(/$/,'!').length,ascii.replace(/^/,'\\u00e9').charCodeAt(0),\
         ascii.replace(/a/g,'$$$&')==='$ab,'.repeat(100),\
         ascii.replace(/a(b)/g,'$1'+'$'+'1')==='bb,'.repeat(100)].join()",
        "true,true,true,true,301,233,true,true",
    );
}

/// The property has a slot like any other now, and a dictionary only after a definition.
/// Neither may show in what a script sees.
#[test]
fn last_index_is_an_ordinary_property() {
    for (source, expected) in [
        (
            "var r=/a/g,d=Object.getOwnPropertyDescriptor(r,'lastIndex');\
             [d.value,d.writable,d.enumerable,d.configurable,Object.keys(r).length,\
             delete r.lastIndex,\
             Object.getOwnPropertyNames(r),Reflect.ownKeys(r).length].join()",
            "0,true,false,false,0,false,lastIndex,1",
        ),
        (
            "function use(r){var n=0;r.lastIndex=1;while(r.exec('aaa'))n+=r.lastIndex;return n}\
             var s=/a/g,d=/a/g;s.extra=1;Object.defineProperty(d,'lastIndex',{value:2});\
             class R extends RegExp{x=1}[use(/a/g),use(/a/g),use(s),use(d),use(new RegExp('a',\
             'g')),\
             use(new R('a','g')),s.extra].join()",
            "5,5,5,5,5,5,1",
        ),
        (
            "var r=Object.freeze(/a/g),e=[];try{r.exec('a')}catch(x){e.push(x.name)}\
             (function(){'use strict';try{r.lastIndex=1}catch(x){e.push(x.name)}})();\
             e.push(r.lastIndex,Object.isFrozen(r));e.join()",
            "TypeError,TypeError,0,true",
        ),
        (
            "var r=/a/g,s=/a/;Object.defineProperty(r,'lastIndex',{value:3,writable:false});\
             s.lastIndex={valueOf:function(){return 0}};[r.lastIndex,s.test('a'),\
             typeof s.lastIndex].join()",
            "3,true,object",
        ),
        (
            "var p=/a/g,c=Object.create(p),read=function(){return c.lastIndex},a=[read(),read()];\
             p.lastIndex=1;a.push(read(),p.test('aa'),read(),p.lastIndex);a.join()",
            "0,0,1,true,2,2",
        ),
    ] {
        check(source, expected);
    }
}

#[test]
fn a_recompiled_regexp_does_not_reuse_its_cached_pattern() {
    check(
        "var r=/a/;var a=[r.test('a')];r.compile('b');a.push(r.test('a'),r.test('b'));a.join()",
        "true,false,true",
    );
    check(
        "var r=/a/;r.lastIndex={valueOf:function(){r.compile('b');return 0}};\
         [r.exec('ab')[0],r.exec('ab')[0]].join()",
        "b,b",
    );
}

#[test]
fn more_live_patterns_than_the_cache_holds_stay_correct() {
    check(
        "var r=[];for(var i=0;i<300;i++)r.push(new RegExp('^p'+i+'$'));var bad=0;\
         for(var round=0;round<2;round++)for(var i=0;i<300;i++){\
         if(!r[i].test('p'+i)||r[i].test('p'+(i+1)))bad++}bad",
        "0",
    );
}

#[test]
fn legacy_statics_keep_the_subject_apart_from_input() {
    check(
        "/(b)(c)?/.exec('abd');RegExp.input='other';\
         [RegExp.input,RegExp.lastMatch,RegExp.leftContext,RegExp.rightContext,RegExp.$1,RegExp.$2].join('|')",
        "other|b|a|d|b|",
    );
    check(
        "var seen=[];'a1b2'.replace(/([a-z])(\\d)/g,function(){seen.push(RegExp.$1+RegExp.$2)});seen.join()",
        "b2,b2",
    );
}

#[test]
fn legacy_statics_forget_the_groups_of_an_older_match() {
    check(
        "/(a)(b)(c)/.exec('abc');/(x)/.exec('x');var a=[RegExp.$1,RegExp.$2,RegExp.$3,RegExp['$+']];\
         /y/.exec('y');a.push(RegExp.$1,RegExp['$+'],RegExp.lastMatch);a.join('|')",
        "x|||x|||y",
    );
}

/// A slice lends its range of the text it was cut from, so every operation has to stay within
/// that range. The copy holds the same text in one piece of its own.
#[test]
fn slices_give_the_same_results_as_a_copy() {
    check(
        "var bad=[];['x','\\u00e9','\\u03c0'].forEach(function(unit){\
         var cut=(unit+'a1 b2 ').repeat(40).slice(60,200),copy=cut.split('').join('');\
         [/\\d/g,/[a-z](\\d)/,/^\\s*|\\s+$/g,/$/,/[^]*/,/(?<=x|^)./g].forEach(function(r){\
         ['','<$1$&>','\\u03c0$`'].forEach(function(t){\
         if(cut.replace(r,t)!==copy.replace(r,t)||cut.search(r)!==copy.search(r)\
         ||String(cut.match(r))!==String(copy.match(r))||cut.split(r).join('~')!==copy.split(r).join('~'))\
         bad.push(unit+r)})})});bad.join()",
        "",
    );
}

#[test]
fn legacy_statics_survive_without_the_constructor() {
    let mut realm = Realm::new().expect("realm");
    eval(
        &mut realm,
        "/(b)/.exec('abc');delete RegExp.prototype.constructor;delete globalThis.RegExp",
    );
    realm.vm.collect_garbage(&mut crate::DefaultHost);
    let length = eval(
        &mut realm,
        "var kept=[];for(var i=0;i<50;i++)kept.push(['x',i]);/(b)/.exec('abc').length",
    );
    assert_eq!(length.as_i32(), Some(2));
    let intact = eval(
        &mut realm,
        "kept.every(function(k,i){return k[0]==='x'&&k[1]===i&&k.length===2})",
    );
    assert_eq!(intact.to_bits(), crate::value::Value::TRUE.to_bits());
}

#[test]
fn legacy_state_is_hidden_from_scripts() {
    check(
        "var keys=Reflect.ownKeys(RegExp.prototype).concat(Reflect.ownKeys(RegExp)).map(String);\
         [keys.length>20,keys.some(function(k){return /legacy/.test(k)})].join()",
        "true,false",
    );
}

#[test]
fn a_loop_over_one_long_subject_sees_every_match() {
    check(
        "var s=new Array(200).join('k\u{e9}y=1; ');var r=/(\\w)=(\\d)/g,m,n=0,last=0;\
         while((m=r.exec(s))){n++;last=m.index}[n,last,s.match(r).length,s.length].join()",
        "199,1388,199,1393",
    );
}

#[test]
fn atom_reclaim_keeps_the_last_index_atom() {
    let mut realm = Realm::new().expect("realm");
    eval(&mut realm, "var r=/a/g;r.test('aa')");
    realm.vm.reclaim_atoms(0);
    eval(
        &mut realm,
        "var unrelated={freshName1:1,freshName2:2,freshName3:3}",
    );
    let index = eval(&mut realm, "r.test('aa');r.lastIndex");
    assert_eq!(index.as_i32(), Some(2));
}

#[test]
fn literal_replace_preserves_last_index_statics_and_edges() {
    check(
        "var r='a-b-c'.replace(/-/g,'+');[r,RegExp.input,RegExp.lastMatch,RegExp.leftContext,\
         RegExp.rightContext,RegExp.lastParen,RegExp.$1].join('|')",
        "a+b+c|a-b-c|-|a-b|c||",
    );
    check(
        "var r=/-/;r.lastIndex=4;['a-b-c'.replace(r,'+'),r.lastIndex,RegExp.leftContext,\
         RegExp.rightContext].join('|')",
        "a+b-c|4|a|b-c",
    );
    check(
        "/(k)ept/.exec('kept');var r=/z/g;r.lastIndex=-0;['abc'.replace(r,'x'),\
         Object.is(r.lastIndex,0),RegExp.$1,RegExp.lastMatch].join('|')",
        "abc|true|k|kept",
    );
    check(
        r#"["a-b".replace(/-/gu,"+"),"a-b".replace(/-/gv,"+"),"aa".replace(/a/gy,"b"),"ba".replace(/a/gy,"b"),"aA".replace(/a/gi,"b"),"a-b".replace(/-/g,"$$$&"),"a-b-c".replace(/-/g,""),"caf\u00e9-\u00e9".replace(/-/g,"\u00e8"),"a\u03c0-b".replace(/-/g,"+")].join("|")"#,
        "a+b|a+b|bb|ba|bb|a$-b|abc|caf\u{e9}\u{e8}\u{e9}|a\u{3c0}+b",
    );
    check(
        "var m;try{'a-b'.replaceAll(/-/,'+')}catch(e){m=e.name}m",
        "TypeError",
    );
    check(
        "var m;try{'a'.repeat(1<<20).replace(/a/g,'x'.repeat(1<<15))}catch(e){m=e.name+':'+e.message}m",
        "RangeError:Invalid string length",
    );
}

#[test]
fn test_and_exec_order_and_inline_match_arrays() {
    check(
        "var m;try{RegExp.prototype.test.call(null,{toString:function(){throw new RangeError()}})}catch(e){m=e.name}m",
        "TypeError",
    );
    check(
        "var r=/a/;[r.test({toString:function(){r.compile('b');return 'b'}}),function(){var s=/a/;return s.test({toString:function(){s.exec=function(){return null};return 'a'}})}()].join('|')",
        "true|false",
    );
    check(
        r#"var m=/(?<n>a)(b)?/d.exec("xa");var before=[m[0],m[1],m[2]===undefined,m.index,m.input,m.groups.n,m.indices[1].join(),Object.keys(m).join()].join("|");delete m.index;m.extra=9;[before,m.index===undefined,m.extra].join("|")"#,
        "a|a|true|1|xa|a|1,2|0,1,2,index,input,groups,indices|true|9",
    );
    check(
        "/(s)eed/.exec('seed');class R extends RegExp{}new R('(x)').exec('x');[RegExp.$1,RegExp.lastMatch].join('|')",
        "s|seed",
    );
}

#[test]
fn flag_parsing_handles_valid_rope_and_invalid_flags() {
    check("new RegExp('a','g'+'i').flags", "gi");
    check(
        r#"var out=[];['gg','z','uv','\u00e9'].forEach(function(f){try{new RegExp('a',f);out.push('ok')}catch(e){out.push(e.name)}});out.join('|')"#,
        "SyntaxError|SyntaxError|SyntaxError|SyntaxError",
    );
}

#[test]
fn string_match_search_and_split_honor_overrides_and_edges() {
    check(
        "var a=['ab'.match(/a/)[0]];var o=RegExp.prototype[Symbol.match];RegExp.prototype[Symbol.match]=function(s){return 'm:'+s};a.push('ab'.match(/a/));Object.defineProperty(RegExp.prototype,Symbol.match,{get:function(){a.push('g');return o}});a.push('ab'.match(/a/)[0]);a.join('|')",
        "a|m:ab|g|a",
    );
    check(
        "var a=['ab'.search(/b/)];var o=RegExp.prototype[Symbol.search];RegExp.prototype[Symbol.search]=function(s){return 99};a.push('ab'.search(/b/));Object.defineProperty(RegExp.prototype,Symbol.search,{get:function(){a.push('g');return o}});a.push('ab'.search(/b/));a.join('|')",
        "1|99|g|1",
    );
    check(
        "var a=['a,b'.split(/,/).join(':')];var o=RegExp.prototype[Symbol.split];RegExp.prototype[Symbol.split]=function(){return ['own']};a.push('a,b'.split(/,/).join(':'));Object.defineProperty(RegExp.prototype,Symbol.split,{get:function(){a.push('g');return o}});a.push('a,b'.split(/,/).join(':'));a.join('|')",
        "a:b|own|g|a:b",
    );
    check(
        "var r=/a/;r[Symbol.match]=function(){return 'om'};var s=/a/;s[Symbol.search]=function(){return 7};var p=/,/;p[Symbol.split]=function(){return ['os']};['a'.match(r),'a'.search(s),'a,b'.split(p)[0]].join('|')",
        "om|7|os",
    );
    check(
        "var seen=0;Object.defineProperty(RegExp,Symbol.species,{get:function(){seen++;return RegExp}});['a,b'.split(/,/).join(':'),seen].join('|')",
        "a:b|1",
    );
    check(
        "var log='';['a,b,c'.split(/,/,{valueOf:function(){log+='v';return 2}}).join(':'),''.split(/a/).length,''.split(/(?:)/).length,'aa'.split(/a/y).join(':'),new String('a,b').split(/,/).join(':'),new String('ab').match(/b/)[0],new String('ab').search(/b/),log].join('|')",
        "a:b|1|0|::|a:b|b|1|v",
    );
}

#[test]
fn plain_test_updates_last_index_and_legacy_statics_exactly() {
    check(
        "var r=/(a)(b)?(c)(d)(e)(f)(g)(h)(i)(j)/d;[r.test('xacdefghijy'),RegExp.input,RegExp.lastMatch,RegExp.lastParen,RegExp.leftContext,RegExp.rightContext,RegExp.$1,RegExp.$2,RegExp.$9].join('|')",
        "true|xacdefghijy|acdefghij|j|x|y|a||i",
    );
    check(
        "var r=/(a)/g;var a=[r.test('ba'),r.lastIndex,RegExp.$1,r.test('ba'),r.lastIndex,RegExp.$1];r.lastIndex=9;a.push(r.test('ba'),r.lastIndex,RegExp.$1);a.join('|')",
        "true|2|a|false|0|a|false|0|a",
    );
    check(
        r#"var r=/(?:(?<x>a)|(?<x>b))\k<x>/;[r.test('zaaz'),RegExp.lastMatch,RegExp.$1,RegExp.$2,r.test('zbbz'),RegExp.lastMatch,RegExp.$1,RegExp.$2].join('|')"#,
        "true|aa|a||true|bb||b",
    );
}

#[test]
fn primitive_last_index_writes_stay_gc_safe_on_old_regexps() {
    let mut realm = Realm::new().expect("realm");
    eval(&mut realm, "var r=/a/g;");
    realm.vm.collect_garbage(&mut crate::DefaultHost);
    let first = eval(&mut realm, "r.test('aa')");
    let second = eval(&mut realm, "r.test('aa')");
    assert_eq!(first.to_bits(), crate::value::Value::TRUE.to_bits());
    assert_eq!(second.to_bits(), crate::value::Value::TRUE.to_bits());
    realm.vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(eval(&mut realm, "r.lastIndex").as_i32(), Some(2));
    eval(&mut realm, "r.lastIndex={valueOf:function(){return 1}}");
    realm.vm.collect_young(&mut crate::DefaultHost);
    eval(
        &mut realm,
        "var filler=[];for(var i=0;i<50;i++)filler.push({i:i})",
    );
    let hit = eval(&mut realm, "r.test('aa')");
    assert_eq!(hit.to_bits(), crate::value::Value::TRUE.to_bits());
    assert_eq!(eval(&mut realm, "r.lastIndex").as_i32(), Some(2));
}
