// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
        ("RegExp.prototype.exec=function(){};/a/g", false),
    ] {
        let value = eval(&mut realm, source);
        assert_eq!(plain::is_plain(&mut realm.vm, value), expected, "{source}");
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
