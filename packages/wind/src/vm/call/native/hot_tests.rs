#[cfg(feature = "local-math-cold")]
#[cfg(feature = "local-math-cold")]
#[cfg(feature = "local-math-cold")]
#[test]
fn plain_json_stringify_needs_no_call_and_the_rest_falls_back() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            var plain = { a: 1, b: [1, 2], c: "x" };
            function spin(n) {
              let size = 0;
              for (let i = 0; i < n; i++) {
                size += JSON.stringify(plain).length + JSON.stringify(plain, null).length;
              }
              return size;
            }
            spin(400);
            "#,
        )
        .expect("warm");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(400)").expect("spin"), "20000");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
    let source = r#"(() => {
      const errName = (fn) => { try { return String(fn()); } catch (e) { return e.name; } };
      const loop = {};
      loop.self = loop;
      const calls = [];
      const custom = { toJSON(key) { calls.push(key); return 7; } };
      return [
        JSON.stringify(undefined), JSON.stringify(), JSON.stringify(() => 1),
        JSON.stringify(custom), calls.length,
        JSON.stringify({ a: 1, b: 2 }, ["b"]),
        JSON.stringify({ a: 1 }, (k, v) => k === "a" ? v + 1 : v),
        JSON.stringify([1], null, 1).length,
        errName(() => JSON.stringify(loop)), errName(() => JSON.stringify(1n)),
      ].join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "|||7|1|{\"b\":2}|{\"a\":2}|6|TypeError|TypeError"
    );
}

