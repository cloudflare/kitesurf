// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn eval_cases(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(
            crate::eval_fresh(source).expect(source),
            *expected,
            "{source}"
        );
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

#[test]
fn instanceof_uses_has_instance_and_ordinary_has_instance() {
    eval_cases(&[
        (
            "(function(){var F={},callCount=0,thisValue,args;F[Symbol.hasInstance]=function(){thisValue=this;args=arguments;callCount++};var r=0 instanceof F;return [callCount,thisValue===F,args.length,args[0],r].join('|')})()",
            "1|true|1|0|false",
        ),
        (
            "(function(){var F={};F[Symbol.hasInstance]=function(){return undefined};var a=0 instanceof F;F[Symbol.hasInstance]=function(){return null};var b=0 instanceof F;F[Symbol.hasInstance]=function(){return 'x'};var c=0 instanceof F;return [a,b,c].join('|')})()",
            "false|false|true",
        ),
        (
            "(function(){var F={};F[Symbol.hasInstance]=function(){return true};var t=0 instanceof F;F[Symbol.hasInstance]=function(){return 1};var o={};var u=o instanceof F;return [t,u,1 instanceof F].join('|')})()",
            "true|true|true",
        ),
        (
            "(function(){var F={[Symbol.hasInstance]:1};try{({}) instanceof F;return 'none'}catch(e){return e.name}})()",
            "TypeError",
        ),
        (
            "(function(){var F={[Symbol.hasInstance]:function(){return false}};try{return ({}) instanceof F}catch(e){return 'THROW '+e.name}})()",
            "false",
        ),
        (
            "(function(){var old=Function.prototype.prototype;Function.prototype.prototype=true;var r=0 instanceof Function.prototype;Function.prototype.prototype=old;return r})()",
            "false",
        ),
        (
            "(function(){var C=function(){};var B=C.bind(null);var o=new B();return [o instanceof C,o instanceof B].join('|')})()",
            "true|true",
        ),
        (
            "(function(){var f=Object.getOwnPropertyDescriptor({get f(){}},'f').get;var r;Object.defineProperty(f,'prototype',{get:function(){throw new RangeError('poison')}});try{f[Symbol.hasInstance]({});r='none'}catch(e){r=e.name}return r})()",
            "RangeError",
        ),
        (
            "(function(){try{({}) instanceof 1;return 'none'}catch(e){return e.name}})()",
            "TypeError",
        ),
    ]);
}

#[test]
fn huge_rope_equality_charges_fuel() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var ropeA = 'x', ropeB = 'x'; \
             for (var i = 0; i < 27; i++) { ropeA += ropeA; ropeB += ropeB } 0",
        )
        .expect("ropes");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine
        .eval_script("var count = 0; while (true) { if (ropeA === ropeB) count++ } count")
        .expect_err("rope fuel");
    assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);
}

#[test]
fn strict_eq_opcodes_handle_constants_and_charge_fuel() {
    eval_cases(&[
        (
            r#"const t = "hello world"; let s = 0; for (let i = 0; i < 11; i++) if (t[i] === "o") s++; s"#,
            "2",
        ),
        (
            r#"[0, -0.0, 0.0, NaN, "0", null, undefined, false].map(v => v === 0 ? 1 : 0).join()"#,
            "1,1,1,0,0,0,0,0",
        ),
    ]);

    let long = "x".repeat(10000);
    let cases = [
        String::from("var eq = (a === b); eq"),
        String::from("if (a === b) 1; else 0"),
        format!("if (a === '{long}') 1; else 0"),
        format!(
            "switch (a) {{ case 'p': 1; break; case 'q': 2; break; case 'r': 3; break; case '{long}': 4; break; default: 0; }}"
        ),
    ];
    for source in &cases {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("var a = 'x'.repeat(10000), b = 'x'.repeat(10000); 0")
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(10);
        let error = engine.eval_script(source).expect_err("fuel");
        assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(engine.realm().vm.fuel, 0);
    }
}
