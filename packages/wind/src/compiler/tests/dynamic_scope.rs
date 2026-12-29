// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;

fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        let source = format!("(function(){{ {body} }})()");
        let got = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(got, *expected, "{body}");
    }
}

#[test]
fn names_resolve_through_dynamic_scopes_where_they_are_compiled() {
    check(&[
        (r#"with({y:8}){ let y=1; with({}){ return y } }"#, "1"),
        (r#"with({y:8}){ let y=1; with({y:3}){ return y } }"#, "3"),
        (
            r#"const c=1; with({}){ try{ c=2 }catch(e){ return e.name+c } }"#,
            "TypeError1",
        ),
        (r#"const c=1; with({c:5}){ c=2; return c }"#, "2"),
        (
            r#"const c=1; with({}){ return (function(){ try{ c=2 }catch(e){ return e.name } })() }"#,
            "TypeError",
        ),
        (
            r#"with({}){ try{ z }catch(e){ return e.name } } let z=1"#,
            "ReferenceError",
        ),
        (
            r#"with({}){ try{ z=1 }catch(e){ return e.name } } let z"#,
            "ReferenceError",
        ),
        (
            r#"let o={x:1}; with(o){ x+=(delete o.x,2) } return o.x"#,
            "3",
        ),
        (
            r#"let x=1,o={x:5}; with(o){ x=(delete o.x,7) } return [x,o.x].join()"#,
            "1,7",
        ),
        (
            r#"let x=1,o={x:5}; with(o){ (()=>{ x++ })(); ++x } return [x,o.x].join()"#,
            "1,7",
        ),
        (
            r#"let o={f(){return this===o}}; with(o){ return [f(),(()=>f())(),f?.(),f(...[])].join() }"#,
            "true,true,true,true",
        ),
        (
            r#"let o={x:{n:4}}; with(o){ return typeof x+typeof q+x.n }"#,
            "objectundefined4",
        ),
        (
            r#"let o={x:1}; with(o){ return [delete x,'x' in o,delete q].join() }"#,
            "true,false,true",
        ),
        (r#"let x=1; with({}){ return delete x }"#, "false"),
        (
            r#"let n=0,p=new Proxy({},{has(t,k){ if(k==='v')n++; return false }}),v=1; with(p){ with({}){ v } } return n"#,
            "1",
        ),
        (
            r#"var o={v:1}; with(o){ var v=5 } return [v,o.v].join()"#,
            ",5",
        ),
        (r#"with({a:1}){ [a]=[4]; ({b:a}={b:a+1}); return a }"#, "5"),
        (
            r#"with({k:0}){ for(k of [1,2]); for(k in {z:1}); return k }"#,
            "z",
        ),
        (
            r#"let r=[]; with({t(s,...v){ r.push(s[0],v[0],this.id) },id:9}){ t`a${1}` } return r.join()"#,
            "a,1,9",
        ),
        (
            r#"with({}){ return typeof Math.max+(function(){ return typeof Math })() }"#,
            "functionobject",
        ),
        (
            r#"with({}){ class A{ m(){ return A.name } } return new A().m() }"#,
            "A",
        ),
        (
            r#"with({x:1}){ return (function*(){ yield x; x=2; yield x })().next().value }"#,
            "1",
        ),
        (
            r#"let g=[]; for(let i=0;i<2;i++) with({}){ g.push(()=>i) } return g.map(f=>f()).join()"#,
            "0,1",
        ),
    ]);
}
