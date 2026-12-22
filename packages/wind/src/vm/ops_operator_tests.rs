// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache License 2.0.

fn eval_cases(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(crate::eval_fresh(source).expect(source), *expected, "{source}");
    }
}

#[test]
fn proxy_typeof_tracks_callable_header_flag() {
    eval_cases(&[
        (
            "[typeof new Proxy(function(){},{}),typeof new Proxy(()=>{},{}),typeof new Proxy(Math.max,{}),typeof new Proxy(eval,{})].join('|')",
            "function|function|function|function",
        ),
        (
            "(function(){var h=Proxy.revocable(function(){},{});h.revoke();return [typeof h.proxy,typeof new Proxy(h.proxy,{})].join('|')})()",
            "function|function",
        ),
        (
            "(function(){var h=Proxy.revocable({},{});h.revoke();return [typeof h.proxy,typeof new Proxy({},{}),typeof new Proxy({}, {get(){}})].join('|')})()",
            "object|object|object",
        ),
        (
            "(function(){var p=new Proxy(function(){},{});return [p instanceof Function,p instanceof Object,typeof p.apply,p.call(null)===undefined].join('|')})()",
            "true|true|function|true",
        ),
        (
            "(function(){var h=Proxy.revocable(function(){},{});h.revoke();try{new h.proxy();return 'none'}catch(e){return (e instanceof TypeError)+'|'+typeof h.proxy}})()",
            "true|function",
        ),
        (
            "(function(){var calls=0;var p=new Proxy(function(){calls++;return calls},{apply:function(t,th,a){return Reflect.apply(t,th,a)+1}});return [typeof p,p(),calls].join('|')})()",
            "function|2|1",
        ),
    ]);
}
