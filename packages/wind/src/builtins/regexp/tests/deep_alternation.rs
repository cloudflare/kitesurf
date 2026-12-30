// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;

use crate::Engine;

/// Evaluates on a small stack, so that a pass that recurses once per alternative overflows it.
fn eval_on_a_small_stack(source: String) -> String {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let mut engine = Engine::new().expect("engine");
            engine.eval_script(&source).expect("result")
        })
        .expect("thread")
        .join()
        .expect("no overflow")
}

#[test]
fn a_pattern_with_many_alternatives_compiles_on_a_small_stack() {
    let source = "var arms=[];for(var i=0;i<50000;i++)arms.push('a'+i+';');\
        var r=new RegExp('('+arms.join('|')+')','gi');\
        [r.exec('A49999;')[0],r.test('b'),/a(b)/.test('ab')].join('|')";
    assert_eq!(
        eval_on_a_small_stack(source.to_owned()),
        "A49999;|false|true"
    );
}

/// The parser turns a lookbehind around, at any depth, and earlier alternatives go first.
#[test]
fn many_alternatives_keep_their_order_and_their_lookbehinds() {
    for arms in [0, 1, 2, 3, 7, 1500, 6000] {
        let source = format!(
            "var arms=[];for(var i=0;i<{arms};i++)arms.push('q'+i+';');\
             arms.push('(?<=ab(c)[x-z]+)d(e|f)\\\\1','x','xy','(xyz)');\
             var r=new RegExp(arms.join('|'),'g');\
             [JSON.stringify(/./.exec('')),'__abcyzdfc__'.replace(r,'<$&,$1,$2>'),\
             'xyz'.match(r).join()].join('|')"
        );
        assert_eq!(
            eval_on_a_small_stack(source),
            "null|__abcyz<dfc,c,f>__|x",
            "{arms} alternatives"
        );
    }
}
