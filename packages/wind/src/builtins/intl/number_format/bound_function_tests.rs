// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::eval_fresh;

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn intl_bound_functions_are_not_constructible() {
    let rows: &[(&str, &str)] = &[
        (
            "(function(){try{new (new Intl.NumberFormat().format)();return 'none'}catch(e){return e.name}})()",
            "TypeError",
        ),
        (
            "(function(){try{Reflect.construct(function(){},[],new Intl.Collator().compare);return true}catch(e){return false}})()",
            "false",
        ),
        (
            "(function(){try{Reflect.construct(function(){},[],new Intl.NumberFormat().format);return true}catch(e){return false}})()",
            "false",
        ),
        (
            "(function(){var f=new Intl.NumberFormat().format;return [typeof f,Object.prototype.toString.call(f),Object.getPrototypeOf(f)===Function.prototype,f.hasOwnProperty('prototype'),f.length,f.name].join('|')})()",
            "function|[object Function]|true|false|1|",
        ),
        (
            "(function(){var c=new Intl.Collator().compare;return [typeof c,Object.getPrototypeOf(c)===Function.prototype,c.hasOwnProperty('prototype'),c.length,new Intl.Collator().compare('a','b')].join('|')})()",
            "function|true|false|2|-1",
        ),
        (
            "(function(){var f=new Intl.NumberFormat('en-US').format;return [f(1234),f('x'),f(1234n)].join('|')})()",
            "1,234|NaN|1,234",
        ),
        (
            "(function(){var nf=new Intl.NumberFormat();return nf.format===nf.format})()",
            "true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
