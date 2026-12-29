// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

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
        String::from("var neq = (a !== b); neq"),
        String::from("if (a === b) 1; else 0"),
        String::from("if (a !== b) 1; else 0"),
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

#[test]
fn strict_eq_fast_answers_non_string_non_bigint_and_mixed_kinds() {
    use crate::value::{BigIntId, ObjectId, StringId, SymbolId, Value};
    use crate::vm::dispatch_cold::{ext_strict_not_eq, strict_eq_fast};

    let s1 = Value::from_string(StringId(1));
    let s2 = Value::from_string(StringId(2));
    let sym1 = Value::from_symbol(SymbolId(1));
    let sym2 = Value::from_symbol(SymbolId(2));
    let bi1 = Value::from_bigint(BigIntId::from_raw(1).expect("bi1"));
    let bi2 = Value::from_bigint(BigIntId::from_raw(2).expect("bi2"));
    let obj1 = Value::from_object(ObjectId::from_raw(1).expect("obj1"));
    let obj2 = Value::from_object(ObjectId::from_raw(2).expect("obj2"));
    let hidden1 = Value::undetectable_object(ObjectId::from_raw(3).expect("hidden1"));
    let hidden2 = Value::undetectable_object(ObjectId::from_raw(4).expect("hidden2"));
    let zero_i32 = Value::from_i32(0);
    let one_i32 = Value::from_i32(1);
    let neg_zero = Value::from_f64(-0.0);
    let one_f64 = Value::from_f64(1.0);
    let near_one = Value::from_f64(1.0 + 1e-10);
    let nan = Value::from_f64(f64::NAN);

    let assert_both = |a: Value, b: Value, expected: Option<bool>| {
        assert_eq!(strict_eq_fast(a, b), expected, "{a:?} === {b:?}");
        assert_eq!(
            ext_strict_not_eq(a, b),
            expected.map(|v| !v),
            "{a:?} !== {b:?}"
        );
    };

    for v in [
        Value::UNDEFINED,
        Value::NULL,
        Value::FALSE,
        Value::TRUE,
        zero_i32,
        neg_zero,
        one_f64,
        s1,
        sym1,
        bi1,
        obj1,
        hidden1,
    ] {
        assert_both(v, v, Some(true));
    }
    assert_both(zero_i32, neg_zero, Some(true));
    assert_both(one_i32, one_f64, Some(true));

    for (a, b) in [
        (nan, nan),
        (nan, zero_i32),
        (nan, s1),
        (one_f64, near_one),
        (Value::UNDEFINED, Value::NULL),
        (Value::FALSE, Value::TRUE),
        (Value::UNDEFINED, Value::FALSE),
        (sym1, sym2),
        (obj1, obj2),
        (hidden1, hidden2),
        (hidden1, obj1),
        (hidden1, Value::UNDEFINED),
        (hidden1, Value::NULL),
        (s1, Value::UNDEFINED),
        (s1, zero_i32),
        (s1, one_f64),
        (s1, sym1),
        (s1, bi1),
        (s1, obj1),
        (bi1, zero_i32),
        (bi1, one_f64),
        (bi1, obj1),
        (obj1, Value::NULL),
    ] {
        assert_both(a, b, Some(false));
        assert_both(b, a, Some(false));
    }

    assert_both(s1, s2, None);
    assert_both(bi1, bi2, None);
}

#[test]
fn strict_eq_and_not_eq_across_all_value_kinds() {
    let source = r#"(() => {
  const s1 = Symbol("a"), s2 = Symbol("a"), sf = Symbol.for("eq-k");
  const o1 = {}, o2 = {}, p1 = new Proxy(o1, {});
  const d1 = "ab" + "c", d2 = "a" + "bc", d3 = "ab" + "d";
  const b1 = 100000000000000000000n + 1n, b2 = 100000000000000000000n + 1n, b3 = 2n;
  const vals = [
    undefined, null, false, true,
    0, -0.0, 1, 1.0 + 1e-10, NaN,
    d1, d2, d3,
    s1, s2, sf, Symbol.for("eq-k"),
    b1, b2, b3,
    o1, o2, p1, new Number(0), new String("abc"), Object(s1), Object(b1),
  ];
  const eqExpr = (a, b) => a === b;
  const neqExpr = (a, b) => a !== b;
  const eqBranch = (a, b) => { if (a === b) return true; return false; };
  const neqBranch = (a, b) => { if (a !== b) return true; return false; };
  let bad = 0, eq = 0;
  for (let i = 0; i < vals.length; i++) {
    for (let j = 0; j < vals.length; j++) {
      const a = vals[i], b = vals[j];
      const r1 = eqExpr(a, b), r2 = !neqExpr(a, b);
      const r3 = eqBranch(a, b), r4 = !neqBranch(a, b);
      if (r1 !== r2 || r1 !== r3 || r1 !== r4) bad++;
      if (r1) eq++;
    }
  }
  const c = [
    d1 === "abc", d1 !== "abc", d3 === "abc", d3 !== "abc",
    s1 === "abc", s1 !== "abc", o1 === "abc", o1 !== "abc",
    undefined === "abc", undefined !== "abc", null === "abc", null !== "abc",
    b1 === 1, b1 !== 1, o1 === null, o1 !== null,
    s1 === undefined, s1 !== undefined, 1.0 + 1e-10 === 1, 1.0 + 1e-10 !== 1,
    -0.0 === 0, -0.0 !== 0, NaN === 0, NaN !== 0,
  ].map(Number).join("");
  return bad + "|" + eq + "|" + c;
})()"#;
    eval_cases(&[(source, "0|33|100101010101010101011001")]);
}

#[test]
fn string_equality_and_switch_fuel_boundaries() {
    let mut engine = crate::Engine::new().expect("engine");
    let lit288 = "a".repeat(288);
    let case64 = "c".repeat(64);
    engine
        .eval_script(&format!(
            "var s1 = 'gam' + 'ma', s2 = 'ga' + 'mma'; \
             var a256 = 'a'.repeat(256), b256 = 'a'.repeat(256); \
             var a257 = 'a'.repeat(257), b257 = 'a'.repeat(257); \
             var a288 = 'a'.repeat(288), b288 = 'a'.repeat(288); \
             var k64 = 'c'.repeat(64); \
             function eqStrict(x, y) {{ return x === y; }} \
             function eqLoose(x, y) {{ return x == y; }} \
             function eqConst(x) {{ return x === '{lit288}' ? 1 : 0; }} \
             function sw64(x) {{ \
                 switch (x) {{ \
                     case '{}': return 1; \
                     case '{}': return 2; \
                     case '{case64}': return 3; \
                     case '{}': return 4; \
                     default: return 0; \
                 }} \
             }} 0",
            "a".repeat(64),
            "b".repeat(64),
            "d".repeat(64),
        ))
        .expect("setup");

    for (expr, expected) in [
        ("eqStrict(s1, s2)", "true"),
        ("eqLoose(s1, s2)", "true"),
        ("eqStrict(a256, b256)", "true"),
        ("eqLoose(a256, b256)", "true"),
        ("'a' === 'b'", "false"),
    ] {
        engine.realm_mut().vm.reset_fuel(1);
        assert_eq!(engine.eval_script(expr).expect(expr), expected, "{expr}");
        assert_eq!(engine.realm().vm.fuel, 1, "{expr}");
    }

    for (expr, ok_fuel, fail_fuel, expected) in [
        ("eqStrict(a257, b257)", 9, 8, "true"),
        ("eqLoose(a257, b257)", 9, 8, "true"),
        ("eqStrict(a288, b288)", 10, 9, "true"),
        ("eqLoose(a288, b288)", 10, 9, "true"),
        ("eqConst(a288)", 10, 9, "1"),
    ] {
        engine.realm_mut().vm.reset_fuel(ok_fuel);
        assert_eq!(engine.eval_script(expr).expect(expr), expected, "{expr}");
        assert_eq!(engine.realm().vm.fuel, 1, "{expr}");
        engine.realm_mut().vm.reset_fuel(fail_fuel);
        let err = engine.eval_script(expr).expect_err(expr);
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError, "{expr}");
        assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE, "{expr}");
        assert_eq!(engine.realm().vm.fuel, 0, "{expr}");
    }

    engine.realm_mut().vm.reset_fuel(20);
    assert_eq!(engine.eval_script("sw64(k64)").expect("sw64"), "3");
    assert!(engine.realm().vm.fuel <= 18);
    engine.realm_mut().vm.reset_fuel(1);
    let err = engine.eval_script("sw64(k64)").expect_err("sw64 fuel");
    assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);
}
