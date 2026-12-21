// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{check, eval};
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
    var out = [], count = 0;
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
    function run(make, label, subject, start, operation) {
        if (count++ % STRIDE !== 0) return;
        var r = make(), result, recorded;
        if (start !== 0) r.lastIndex = start;
        try { result = OPERATIONS[operation](r, subject); } catch (e) { result = e.name; }
        recorded = statics();
        out.push([label, subject.length, start, operation, show(result), r.lastIndex,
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
    var SUBJECTS = ['', 'a', 'ab', 'aab b', 'ba1 a2\nab', 'caf\u00e9 \u00e9a', '\ud83d\ude00a\ud83d',
        'x, y ,z', new Array(60).join('ab ') + 'a1'];
"#;

/// A collection runs before every allocation in the other build, so it takes far fewer of the
/// combinations. The strides share no factor with any list, so each list is still covered.
fn stride(step: usize) -> usize {
    if cfg!(feature = "gc_zeal") { step * 61 } else { step }
}

#[test]
fn constructed_regexps_agree_with_the_generic_path() {
    let step = stride(29);
    same_on_both_paths(&format!(
        r#"var STRIDE = {step};{REPORT}
        var SOURCES = ['a', '(a)|b', '(?<x>a)(?<y>b)?', '(a*)*b?', '^a', 'b$', '\\b', '', '[^a]', '(?=a)', '.',
            '\\s*,\\s*', '(\\w)(\\d)?', '\\u00e9', '[\\u00e0-\\u00fd]+', '\\ud83d', '(?<=a)b', 'a|', '(z)?a', '\\d$'];
        var FLAGS = ['', 'g', 'y', 'gy', 'gi', 'u', 'gu', 'gm', 'dg', 'v'];
        SOURCES.forEach(function(source) {{ FLAGS.forEach(function(flags) {{
            SUBJECTS.forEach(function(subject) {{ [0, 1, 4].forEach(function(start) {{
                Object.keys(OPERATIONS).forEach(function(operation) {{
                    run(function() {{ return new RegExp(source, flags); }}, source + '/' + flags, subject, start, operation);
                }});
            }}); }});
        }}); }});
        out.join('\n')"#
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
        LITERALS.forEach(function(make, index) {{ SUBJECTS.forEach(function(subject) {{
            Object.keys(OPERATIONS).forEach(function(operation) {{ run(make, index, subject, 0, operation); }});
        }}); }});
        out.join('\n')"#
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
        "1",
    );
    check(
        "class R extends RegExp{exec(s){return null}};class S extends RegExp{};\
         ['aa'.replace(new R('a','g'),'b'),'aa'.replace(new S('a','g'),'b')].join()",
        "aa,bb",
    );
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
        "a,b",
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
    eval(&mut realm, "var unrelated={freshName1:1,freshName2:2,freshName3:3}");
    let index = eval(&mut realm, "r.test('aa');r.lastIndex");
    assert_eq!(index.as_i32(), Some(2));
}
