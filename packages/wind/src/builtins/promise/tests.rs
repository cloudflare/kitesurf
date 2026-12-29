use crate::host::HostHooks;
    let mut realm = Realm::with_proposals().expect("realm");

#[test]
fn plain_array_combinators_keep_the_slow_path_for_what_a_page_can_see() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var raceValue = "unset", fastRace = "unset", patched = "unset", calls = 0, later = null;
        var obj = {}, held = Promise.resolve(obj);
        obj.then = function(r) { later = r; };
        Promise.race([held, Promise.resolve("second")])
          .then(function(v) { raceValue = v; });
        Promise.race([Promise.resolve(1), Promise.resolve(2), 3])
          .then(function(v) { fastRace = v; });
        var original = Promise.resolve;
        Promise.resolve = function(v) { calls++; return original.call(Promise, v); };
        Promise.all([1, 2]).then(function(v) { patched = v.join("+") + ":" + calls; });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let _ = eval_drain(&mut realm, &mut host, "later('late')");
    let values = eval_drain(
        &mut realm,
        &mut host,
        "[raceValue, fastRace, patched].join('|')",
    )
    .expect("values");
    assert_eq!(values, "late|1|1+2:2");
}

#[test]
fn finally_passes_its_own_outcome_through_and_waits_for_a_thenable() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var out = [];
        Promise.resolve(5).finally(function() {}).then(function(v) { out.push("v" + v); });
        Promise.reject("r").finally(function() {}).catch(function(e) { out.push("e" + e); });
        Promise.resolve(6).finally(function() { return { then: function(r) { r(9); } }; })
          .then(function(v) { out.push("t" + v); });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let out = eval_drain(&mut realm, &mut host, "out.sort().join(',')").expect("out");
    assert_eq!(out, "er,t6,v5");
}

#[test]
fn new_promise_takes_its_prototype_from_the_new_target() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var value = 0, ownProto = false, threw = "none";
        new Promise(function(resolve) { resolve(4); }).then(function(v) { value = v; });
        class Sub extends Promise {}
        ownProto = Object.getPrototypeOf(new Sub(function(resolve) { resolve(5); })) ===
          Sub.prototype;
        try { Promise(function() {}); } catch (e) { threw = e.name; }
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let text =
        eval_drain(&mut realm, &mut host, "[value, ownProto, threw].join('|')").expect("text");
    assert_eq!(text, "4|true|TypeError");
}
